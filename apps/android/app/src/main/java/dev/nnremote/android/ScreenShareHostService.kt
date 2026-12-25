package dev.nnremote.android

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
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
    }

    private var projection: MediaProjection? = null
    private var virtualDisplay: VirtualDisplay? = null
    private var encoder: MediaCodec? = null
    private val running = AtomicBoolean(false)
    private val activeWindowEpoch = AtomicLong(0L)
    private var hostPtr: Long = 0L
    private var drainThread: Thread? = null
    private var spsPpsHeader: ByteArray? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            stopCapture()
            stopSelf()
            return START_NOT_STICKY
        }
        startForegroundNotification()
        activeService = this

        val resultCode = intent?.getIntExtra(EXTRA_RESULT_CODE, 0) ?: 0
        @Suppress("DEPRECATION")
        val data: Intent? = intent?.getParcelableExtra(EXTRA_RESULT_DATA)
        hostPtr = intent?.getLongExtra(EXTRA_HOST_PTR, 0L) ?: 0L

        if (resultCode != 0 && data != null && hostPtr != 0L) {
            startProjectionPipeline(resultCode, data)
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
        val nm = getSystemService(NotificationManager::class.java)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val ch = NotificationChannel(CHANNEL_ID, "NNRemote 被控端共享", NotificationManager.IMPORTANCE_LOW)
            nm.createNotificationChannel(ch)
        }
        val builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Notification.Builder(this, CHANNEL_ID)
        } else {
            @Suppress("DEPRECATION")
            Notification.Builder(this)
        }
        val notif = builder
            .setContentTitle("NNRemote 被控端正在共享屏幕")
            .setContentText("端到端加密直连中，随时可点击停止共享")
            .setSmallIcon(android.R.drawable.presence_video_online)
            .build()
        startForeground(NOTIF_ID, notif)
    }

    private fun startProjectionPipeline(resultCode: Int, data: Intent) {
        stopCapture()
        val mgr = getSystemService(MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        val mp = mgr.getMediaProjection(resultCode, data) ?: return
        projection = mp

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
        mc.configure(fmt, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
        val inputSurface = mc.createInputSurface()
        mc.start()
        encoder = mc

        virtualDisplay = mp.createVirtualDisplay(
            "NNRemoteDisplay",
            codedW,
            codedH,
            dm.densityDpi,
            DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
            inputSurface,
            null,
            null
        )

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
                        if (epoch != 0L && hostPtr != 0L) {
                            val payload = if (isIdr && spsPpsHeader != null) {
                                spsPpsHeader!! + raw
                            } else {
                                raw
                            }
                            NNCoreJni.nativeHostPublishVideoFrame(
                                hostPtr,
                                epoch,
                                info.presentationTimeUs,
                                NNCoreJni.CODEC_H264,
                                isIdr,
                                codedW,
                                codedH,
                                visW,
                                visH,
                                payload
                            )
                        }
                    }
                }
                mc.releaseOutputBuffer(idx, false)
            }
        }, "nn-android-enc-drain").also { it.start() }
    }

    private fun stopCapture() {
        running.set(false)
        runCatching { drainThread?.join(500) }
        drainThread = null
        runCatching { virtualDisplay?.release() }
        virtualDisplay = null
        runCatching { encoder?.stop() }
        runCatching { encoder?.release() }
        encoder = null
        runCatching { projection?.stop() }
        projection = null
    }

    override fun onDestroy() {
        stopCapture()
        if (activeService === this) activeService = null
        super.onDestroy()
    }
}
