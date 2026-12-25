package dev.nnremote.android

import android.content.Context
import android.util.AttributeSet
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import kotlin.math.abs

/**
 * Android 远端控制画布（`SurfaceView` 零拷贝直连 `MediaCodec`）：
 * - 支持直触模式（点击/拖拽/双指滚轮）与触控板相对拖动模式；
 * - 外接蓝牙/USB 键盘经 `NNCoreJni.nativeAndroidKeycodeToHid` 统一映射为规范 USB HID。
 */
class RemoteStageView @JvmOverloads constructor(
    context: Context,
    attrs: AttributeSet? = null
) : SurfaceView(context, attrs), SurfaceHolder.Callback {

    var trackpadMode: Boolean = false
    var onSurfaceAvailable: ((SurfaceHolder?) -> Unit)? = null
    var onMouseEvent: ((actionKind: Int, button: Int, normX: Float, normY: Float) -> Unit)? = null
    var onScrollEvent: ((dx: Float, dy: Float, normX: Float, normY: Float) -> Unit)? = null
    var onKeyEventHid: ((isDown: Boolean, hid: Int) -> Unit)? = null

    private var virtualX = 0.5f
    private var virtualY = 0.5f
    private var lastX = 0f
    private var lastY = 0f
    private var moved = false
    private var twoFingerStartY = 0f

    init {
        isFocusable = true
        isFocusableInTouchMode = true
        holder.addCallback(this)
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        onSurfaceAvailable?.invoke(holder)
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        onSurfaceAvailable?.invoke(holder)
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        onSurfaceAvailable?.invoke(null)
    }

    fun sendRightClickAtCursor() {
        onMouseEvent?.invoke(NNCoreJni.INPUT_MOUSE_DOWN, 2, virtualX, virtualY)
        onMouseEvent?.invoke(NNCoreJni.INPUT_MOUSE_UP, 2, virtualX, virtualY)
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        val w = width.coerceAtLeast(1).toFloat()
        val h = height.coerceAtLeast(1).toFloat()

        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                requestFocus()
                lastX = event.x
                lastY = event.y
                moved = false
                if (!trackpadMode) {
                    virtualX = (event.x / w).coerceIn(0f, 1f)
                    virtualY = (event.y / h).coerceIn(0f, 1f)
                    onMouseEvent?.invoke(NNCoreJni.INPUT_MOUSE_DOWN, 1, virtualX, virtualY)
                }
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                if (event.pointerCount == 2) {
                    twoFingerStartY = (event.getY(0) + event.getY(1)) / 2f
                    moved = false
                }
            }
            MotionEvent.ACTION_MOVE -> {
                if (event.pointerCount >= 2) {
                    val midY = (event.getY(0) + event.getY(1)) / 2f
                    val dy = (midY - twoFingerStartY) * 0.35f
                    if (abs(dy) > 0.5f) {
                        moved = true
                        twoFingerStartY = midY
                        onScrollEvent?.invoke(0f, dy, virtualX, virtualY)
                    }
                } else {
                    val dx = event.x - lastX
                    val dy = event.y - lastY
                    if (abs(dx) > 4f || abs(dy) > 4f) moved = true
                    lastX = event.x
                    lastY = event.y
                    if (trackpadMode) {
                        virtualX = (virtualX + (dx / w) * 1.4f).coerceIn(0f, 1f)
                        virtualY = (virtualY + (dy / h) * 1.4f).coerceIn(0f, 1f)
                    } else {
                        virtualX = (event.x / w).coerceIn(0f, 1f)
                        virtualY = (event.y / h).coerceIn(0f, 1f)
                    }
                    onMouseEvent?.invoke(NNCoreJni.INPUT_MOUSE_MOVE, 0, virtualX, virtualY)
                }
            }
            MotionEvent.ACTION_POINTER_UP -> {
                if (event.pointerCount == 2 && !moved) {
                    sendRightClickAtCursor()
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                if (trackpadMode) {
                    if (!moved) {
                        onMouseEvent?.invoke(NNCoreJni.INPUT_MOUSE_DOWN, 1, virtualX, virtualY)
                        onMouseEvent?.invoke(NNCoreJni.INPUT_MOUSE_UP, 1, virtualX, virtualY)
                    }
                } else {
                    onMouseEvent?.invoke(NNCoreJni.INPUT_MOUSE_UP, 1, virtualX, virtualY)
                }
            }
        }
        return true
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean {
        val hid = NNCoreJni.nativeAndroidKeycodeToHid(keyCode)
        if (hid != 0) {
            onKeyEventHid?.invoke(true, hid)
            return true
        }
        return super.onKeyDown(keyCode, event)
    }

    override fun onKeyUp(keyCode: Int, event: KeyEvent): Boolean {
        val hid = NNCoreJni.nativeAndroidKeycodeToHid(keyCode)
        if (hid != 0) {
            onKeyEventHid?.invoke(false, hid)
            return true
        }
        return super.onKeyUp(keyCode, event)
    }
}
