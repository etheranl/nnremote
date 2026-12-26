package dev.nnremote.android

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.app.PendingIntent
import android.content.Intent
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import android.os.IBinder
import android.os.Handler
import android.os.Looper
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/**
 * Android 被控端（Host）零拷贝硬件录屏前景服务：
 * `MediaProjection` -> `VirtualDisplay` -> `MediaCodec.createInputSurface()` 硬件 H.264 编码 ->
 * 直送 `NNCoreJni.nativeHostPublishVideoFrame` 经 `iroh` QUIC 推流给控制端。
 */
class ScreenShareHostService : Service() {

    companion object {
        const val ACTION_START = "dev.nnremote.android.HOST_START"
        const val ACTION_STOP = "dev.nnremote.android.HOST_STOP"
        const val EXTRA_RESULT_CODE = "result_code"
        const val EXTRA_RESULT_DATA = "result_data"
        const val EXTRA_HOST_PTR = "host_ptr"

        private const val CHANNEL_ID = "nnremote_host_channel"
        private const val NOTIF_ID = 7001

        @Volatile
        var activeService: ScreenShareHostService? = null
            private set

        // Accessed on the main looper. An Intent arriving after a cancelled start must
        // never publish frames to a released native host.
        private var pendingHost = 0L
        private var listener: ((Boolean) -> Unit)? = null

        fun prepare(ptr: Long, onChange: (Boolean) -> Unit) {
            pendingHost = ptr
            listener = onChange
        }

        fun finishSharing() {
            listener = null
            pendingHost = 0L
            activeService?.finishCapture()
        }
    }

    private var projection: MediaProjection? = null
    private var virtualDisplay: VirtualDisplay? = null
    private var encoder: MediaCodec? = null
    private val running = AtomicBoolean(false)
    private val activeWindowEpoch = AtomicLong(0L)
    private val publishLock = Any()
    private var hostPtr = 0L
    private val main = Handler(Looper.getMainLooper())
    private var drainThread: Thread? = null
    private var spsPpsHeader: ByteArray? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            finishCapture()
            return START_NOT_STICKY
        }
        val requested = intent?.getLongExtra(EXTRA_HOST_PTR, 0L) ?: 0L
        if (requested == 0L || pendingHost != requested || activeService != null) {
            if (activeService == null) stopSelf(startId)
            return START_NOT_STICKY
        }
        pendingHost = 0L
        activeService = this
        hostPtr = requested
        val resultCode = intent?.getIntExtra(EXTRA_RESULT_CODE, 0) ?: 0
        @Suppress("DEPRECATION")
        val data: Intent? = intent?.getParcelableExtra(EXTRA_RESULT_DATA)
        runCatching {
            startForegroundNotification()
            startProjectionPipeline(resultCode, requireNotNull(data))
        }.onSuccess {
            listener?.invoke(true)
        }.onFailure {
            finishCapture()
        }
        return START_NOT_STICKY
    }

    fun setSubscribedWindowEpoch(epoch: Long) {
        activeWindowEpoch.set(epoch)
        if (epoch != 0L) requestKeyFrame()
    }

    fun requestKeyFrame() {
        runCatching {
            val b = Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0) }
            encoder?.setParameters(b)
        }
    }

    fun updateBitrate(bitrateBps: Int) {
        runCatching {
            val clamped = bitrateBps.coerceIn(500_000, 25_000_000)
            val b = Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, clamped) }
            encoder?.setParameters(b)
        }
    }

    private fun startForegroundNotification() {
        val strings = AndroidI18n(this)
        val channel = NotificationChannel(CHANNEL_ID, strings.t("section.host"), NotificationManager.IMPORTANCE_LOW)
        getSystemService(NotificationManager::class.java)?.createNotificationChannel(channel)
        val stop = PendingIntent.getService(
            this, 0, Intent(this, ScreenShareHostService::class.java).setAction(ACTION_STOP),
            PendingIntent.FLAG_IMMUTABLE
        )
        val notif = Notification.Builder(this, CHANNEL_ID)
            .setContentTitle("NNRemote · " + strings.t("host.running"))
            .setContentText(strings.t("host.notice"))
            .setContentIntent(PendingIntent.getActivity(this, 0,
                Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
                PendingIntent.FLAG_IMMUTABLE))
            .setSmallIcon(android.R.drawable.presence_video_online)
            .setOngoing(true)
            .addAction(Notification.Action.Builder(null, strings.t("btn.host_stop"), stop).build())
            .build()
        startForeground(NOTIF_ID, notif)
    }

    private fun startProjectionPipeline(resultCode: Int, data: Intent) {
        val mgr = getSystemService(MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        val mp = requireNotNull(mgr.getMediaProjection(resultCode, data))
        projection = mp
        // Required before createVirtualDisplay on Android 14 and later.
        mp.registerCallback(object : MediaProjection.Callback() {
            override fun onStop() {
                if (projection === mp) finishCapture()
            }
        }, main)

        val dm = resources.displayMetrics
        // 16px 对齐编码尺寸，避免部分 Android 硬件编码器对非 16 倍数宽高报错
        val visW = dm.widthPixels.coerceAtMost(1280)
        val visH = ((dm.heightPixels.toFloat() / dm.widthPixels) * visW).toInt().coerceAtLeast(320)
        val codedW = (visW + 15) and 15.inv()
        val codedH = (visH + 15) and 15.inv()

        val fmt = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, codedW, codedH).apply {
            setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
            setInteger(MediaFormat.KEY_BIT_RATE, 6_000_000)
            setInteger(MediaFormat.KEY_FRAME_RATE, 60)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 3)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
            }
        }
        val mc = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        encoder = mc
        mc.configure(fmt, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
        val inputSurface = mc.createInputSurface()
        try {
            mc.start()
            virtualDisplay = requireNotNull(mp.createVirtualDisplay(
                "NNRemoteDisplay", codedW, codedH, dm.densityDpi,
                DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR, inputSurface, null, null
            ))
        } finally {
            inputSurface.release()
        }

        running.set(true)
        drainThread = Thread({
            val info = MediaCodec.BufferInfo()
            while (running.get()) {
                val idx = try {
                    mc.dequeueOutputBuffer(info, 20_000)
                } catch (_: Throwable) {
                    break
                }
                if (idx < 0) continue
                val buf = mc.getOutputBuffer(idx)
                if (buf != null && info.size > 0) {
                    buf.position(info.offset)
                    buf.limit(info.offset + info.size)
                    val raw = ByteArray(info.size)
                    buf.get(raw)

                    val isConfig = (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                    val isIdr = (info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0
                    if (isConfig) {
                        spsPpsHeader = raw
                    } else {
                        val epoch = activeWindowEpoch.get()
                        if (epoch != 0L) {
                            val payload = if (isIdr && spsPpsHeader != null) {
                                spsPpsHeader!! + raw
                            } else {
                                raw
                            }
                            synchronized(publishLock) {
                                if (hostPtr != 0L) NNCoreJni.nativeHostPublishVideoFrame(
                                    hostPtr, epoch, info.presentationTimeUs, NNCoreJni.CODEC_H264,
                                    isIdr, codedW, codedH, visW, visH, payload
                                )
                            }
                        }
                    }
                }
                mc.releaseOutputBuffer(idx, false)
            }
            main.post { if (encoder === mc && running.get()) finishCapture() }
        }, "nn-android-enc-drain").also { it.start() }
    }

    private fun finishCapture() {
        if (activeService !== this) {
            stopSelf()
            return
        }
        activeService = null
        val callback = listener
        listener = null
        running.set(false)
        synchronized(publishLock) { hostPtr = 0L }
        activeWindowEpoch.set(0L)
        spsPpsHeader = null
        runCatching { drainThread?.join(500) }
        drainThread = null
        runCatching { virtualDisplay?.release() }
        virtualDisplay = null
        runCatching { encoder?.stop() }
        runCatching { encoder?.release() }
        encoder = null
        runCatching { projection?.stop() }
        projection = null
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
        callback?.invoke(false)
    }

    override fun onDestroy() {
        if (activeService === this) finishCapture()
        super.onDestroy()
    }
}
