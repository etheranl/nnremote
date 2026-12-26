package dev.nnremote.android

import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Color
import android.os.Bundle
import android.view.Gravity
import android.view.ViewGroup
import android.widget.FrameLayout
import androidx.appcompat.app.AppCompatActivity
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.core.content.ContextCompat
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.MultiFormatReader
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeWriter
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Android 原生离线二维码扫码与生成工具（CameraX + ZXing，零 Google Play 依赖，全机型通用）：
 * - 扫码同时识别裸 `nnr1:...` 票据与 `#ticket=nnr1:...` 一键邀请链接；
 * - 提供 `renderQrBitmap` 供 Android Host 端直接展示配对二维码。
 */
class QrScanActivity : AppCompatActivity() {

    companion object {
        const val CAMERA_UNAVAILABLE = RESULT_FIRST_USER
        const val EXTRA_SCANNED_TICKET = "scanned_ticket"

        fun renderQrBitmap(content: String, sizePx: Int = 512): Bitmap? {
            if (content.isEmpty()) return null
            return runCatching {
                val matrix = QRCodeWriter().encode(content, BarcodeFormat.QR_CODE, sizePx, sizePx)
                val pixels = IntArray(sizePx * sizePx)
                for (y in 0 until sizePx) {
                    val row = y * sizePx
                    for (x in 0 until sizePx) {
                        pixels[row + x] = if (matrix[x, y]) Color.BLACK else Color.WHITE
                    }
                }
                Bitmap.createBitmap(sizePx, sizePx, Bitmap.Config.ARGB_8888).apply {
                    setPixels(pixels, 0, sizePx, 0, 0, sizePx, sizePx)
                }
            }.getOrNull()
        }
    }

    private val analyzerExecutor = Executors.newSingleThreadExecutor()
    private val didEmit = AtomicBoolean(false)
    private val reader = MultiFormatReader().apply {
        setHints(mapOf(DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE)))
    }
    private lateinit var previewView: PreviewView

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        val root = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
            layoutParams = ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT
            )
        }
        previewView = PreviewView(this).apply {
            layoutParams = FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT
            )
        }
        root.addView(previewView)

        val ui = MobileTheme(this, true)
        val strings = AndroidI18n(this)
        root.addView(ui.action(strings.t("btn.cancel"), 0xaa171719.toInt()) { finish() },
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.START
            ).apply { setMargins(dp(16), dp(16), dp(16), 0) })
        val prompt = ui.label(strings.t("scan.hint"), 17, Color.WHITE, true).apply {
            background = ui.shape(0xc0171719.toInt(), 18)
            gravity = Gravity.CENTER
            pad(18, 14)
        }
        root.addView(prompt, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            Gravity.CENTER_HORIZONTAL or Gravity.BOTTOM
        ).apply { setMargins(dp(24), 0, dp(24), dp(42)) })

        setContentView(root)
        startCamera()
    }

    private fun startCamera() {
        val future = ProcessCameraProvider.getInstance(this)
        future.addListener({
            if (isDestroyed || isFinishing) return@addListener
            runCatching {
                val provider = future.get()
                val preview = Preview.Builder().build().also {
                    it.surfaceProvider = previewView.surfaceProvider
                }
                val analysis = ImageAnalysis.Builder()
                    .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                    .build().also {
                        it.setAnalyzer(analyzerExecutor) { image -> analyzeFrame(image) }
                    }
                val camera = if (provider.hasCamera(CameraSelector.DEFAULT_BACK_CAMERA))
                    CameraSelector.DEFAULT_BACK_CAMERA else CameraSelector.DEFAULT_FRONT_CAMERA
                provider.unbindAll()
                provider.bindToLifecycle(this, camera, preview, analysis)
            }.onFailure {
                setResult(CAMERA_UNAVAILABLE)
                finish()
            }
        }, ContextCompat.getMainExecutor(this))
    }

    private fun analyzeFrame(image: ImageProxy) {
        try {
            if (didEmit.get()) return
            val plane = image.planes[0]
            val buf = plane.buffer
            val yBytes = ByteArray(buf.remaining())
            buf.get(yBytes)
            val src = PlanarYUVLuminanceSource(
                yBytes,
                plane.rowStride,
                image.height,
                0,
                0,
                image.width.coerceAtMost(plane.rowStride),
                image.height,
                false
            )
            val bitmap = BinaryBitmap(HybridBinarizer(src))
            val text = reader.decodeWithState(bitmap)?.text ?: return
            if (text.contains("nnr1:") && didEmit.compareAndSet(false, true)) {
                runOnUiThread {
                    setResult(RESULT_OK, Intent().putExtra(EXTRA_SCANNED_TICKET, text))
                    finish()
                }
            }
        } catch (_: Exception) {
            // 未识别到二维码时静默跳过本帧
        } finally {
            reader.reset()
            image.close()
        }
    }

    override fun onDestroy() {
        analyzerExecutor.shutdownNow()
        super.onDestroy()
    }
}
