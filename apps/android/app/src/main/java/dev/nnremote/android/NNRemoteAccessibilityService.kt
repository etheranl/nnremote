package dev.nnremote.android

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.graphics.Path
import android.util.DisplayMetrics
import android.view.accessibility.AccessibilityEvent

/**
 * Android 被控端（Host）无障碍输入注入服务：
 * 接收来自已授权远端控制端的归一化点击/滑动与系统键事件，通过 `dispatchGesture` 安全注入。
 */
class NNRemoteAccessibilityService : AccessibilityService() {

    companion object {
        @Volatile
        var instance: NNRemoteAccessibilityService? = null
            private set
    }

    private var dragStartX = 0f
    private var dragStartY = 0f
    private var dragActive = false

    override fun onServiceConnected() {
        super.onServiceConnected()
        instance = this
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {}

    override fun onInterrupt() {}

    override fun onDestroy() {
        if (instance === this) instance = null
        super.onDestroy()
    }

    fun injectRemoteInput(
        actionKind: Int,
        button: Int,
        scancode: Int,
        normX: Float,
        normY: Float
    ) {
        val dm: DisplayMetrics = resources.displayMetrics
        val sx = (normX.coerceIn(0f, 1f) * dm.widthPixels)
        val sy = (normY.coerceIn(0f, 1f) * dm.heightPixels)

        when (actionKind) {
            NNCoreJni.INPUT_MOUSE_DOWN -> {
                if (button == 2) {
                    performGlobalAction(GLOBAL_ACTION_BACK)
                } else {
                    dragStartX = sx
                    dragStartY = sy
                    dragActive = true
                }
            }
            NNCoreJni.INPUT_MOUSE_UP -> {
                if (dragActive) {
                    dragActive = false
                    dispatchStroke(dragStartX, dragStartY, sx, sy, 80L)
                }
            }
            NNCoreJni.INPUT_MOUSE_CLICK -> {
                dispatchStroke(sx, sy, sx, sy, 40L)
            }
            NNCoreJni.INPUT_KEY_DOWN -> {
                when (scancode) {
                    0x29 -> performGlobalAction(GLOBAL_ACTION_BACK) // Esc -> Back
                    0x4A -> performGlobalAction(GLOBAL_ACTION_HOME) // Home -> Home
                }
            }
        }
    }

    private fun dispatchStroke(x1: Float, y1: Float, x2: Float, y2: Float, durationMs: Long) {
        val path = Path().apply {
            moveTo(x1, y1)
            if (x1 != x2 || y1 != y2) lineTo(x2, y2)
        }
        val stroke = GestureDescription.StrokeDescription(path, 0, durationMs)
        val gesture = GestureDescription.Builder().addStroke(stroke).build()
        dispatchGesture(gesture, null, null)
    }
}
