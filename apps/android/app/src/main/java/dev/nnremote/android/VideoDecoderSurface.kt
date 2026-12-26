package dev.nnremote.android

import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.view.Surface

/**
 * Android 原生硬件低延迟解码器（`MediaCodec` 零拷贝直出 GPU `Surface`）：
 * - 同时支持 H.264 (`video/avc`) 必选底线与 HEVC (`video/hevc`)；
 * - Android 11+ 开启 `KEY_LOW_LATENCY = 1` 与最高 `KEY_OPERATING_RATE` 压缩帧缓冲排队；
 * - 分辨率或编码切换自动重建解码器，遇到异常自动触发 `onNeedsKeyFrame` 恢复。
 */
class VideoDecoderSurface(
    private val onNeedsKeyFrame: () -> Unit
) {
    private val lock = Any()
    private var surface: Surface? = null
    private var codec: MediaCodec? = null
    private var activeMime: String? = null
    private var activeW: Int = 0
    private var activeH: Int = 0

    fun attachSurface(newSurface: Surface?) {
        synchronized(lock) {
            if (surface != newSurface) {
                releaseLocked()
                surface = newSurface
            }
        }
    }

    fun decode(
        annexB: ByteArray,
        codecCode: Int,
        ptsUs: Long,
        codedWidth: Int,
        codedHeight: Int,
        isIdr: Boolean
    ): Boolean {
        synchronized(lock) {
            val targetSurface = surface ?: return false
            if (!targetSurface.isValid) return false

            val mime = if (codecCode == NNCoreJni.CODEC_HEVC) {
                MediaFormat.MIMETYPE_VIDEO_HEVC
            } else {
                MediaFormat.MIMETYPE_VIDEO_AVC
            }
            val w = codedWidth.coerceAtLeast(16)
            val h = codedHeight.coerceAtLeast(16)

            if (codec == null || activeMime != mime || activeW != w || activeH != h) {
                if (!isIdr) {
                    onNeedsKeyFrame()
                    return false
                }
                if (!reconfigureLocked(mime, w, h, targetSurface)) {
                    onNeedsKeyFrame()
                    return false
                }
            }

            val mc = codec ?: return false
            var rendered = false
            try {
                val inIdx = mc.dequeueInputBuffer(8_000)
                if (inIdx >= 0) {
                    val buf = mc.getInputBuffer(inIdx) ?: return false
                    buf.clear()
                    buf.put(annexB)
                    val flags = if (isIdr) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                    mc.queueInputBuffer(inIdx, 0, annexB.size, ptsUs, flags)
                }

                val info = MediaCodec.BufferInfo()
                while (true) {
                    val outIdx = mc.dequeueOutputBuffer(info, 0)
                    when {
                        outIdx >= 0 -> {
                            // render = true 直接零拷贝上屏到 GPU Surface
                            mc.releaseOutputBuffer(outIdx, true)
                            rendered = true
                        }
                        outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> continue
                        else -> break
                    }
                }
            } catch (_: Exception) {
                releaseLocked()
                onNeedsKeyFrame()
            }
            return rendered
        }
    }

    private fun reconfigureLocked(mime: String, width: Int, height: Int, targetSurface: Surface): Boolean {
        releaseLocked()
        return try {
            val mc = MediaCodec.createDecoderByType(mime)
            val fmt = MediaFormat.createVideoFormat(mime, width, height)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                fmt.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            fmt.setInteger(MediaFormat.KEY_OPERATING_RATE, Short.MAX_VALUE.toInt())
            mc.configure(fmt, targetSurface, null, 0)
            mc.start()
            codec = mc
            activeMime = mime
            activeW = width
            activeH = height
            true
        } catch (_: Exception) {
            releaseLocked()
            false
        }
    }

    fun release() {
        synchronized(lock) {
            releaseLocked()
        }
    }

    private fun releaseLocked() {
        runCatching { codec?.stop() }
        runCatching { codec?.release() }
        codec = null
        activeMime = null
        activeW = 0
        activeH = 0
    }
}
