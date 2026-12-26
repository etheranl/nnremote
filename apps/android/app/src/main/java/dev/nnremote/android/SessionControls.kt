package dev.nnremote.android

import android.app.AlertDialog
import android.graphics.Color
import android.text.TextUtils
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.ProgressBar
import kotlin.math.roundToInt
import androidx.core.view.isVisible

internal class SessionControls(
    private val ui: MobileTheme,
    private val strings: AndroidI18n,
    val surface: RemoteStageView,
    chooseWindow: () -> Unit,
    private val resolution: () -> Unit,
    private val scale: () -> Unit,
    private val clipboard: () -> Unit,
    private val preferences: () -> Unit,
    inputText: () -> Unit,
    private val switchMode: () -> Unit,
    private val press: (Int, Boolean) -> Unit,
    disconnect: () -> Unit
) {
    private val context = ui.context
    private fun t(key: String) = strings.t(key)
    val view = ui.column().apply { setBackgroundColor(Color.BLACK) }
    val badge = ui.label(t("status.connected"), 12, ui.secondary).apply {
        maxLines = 1
        maxWidth = context.dp(125)
        ellipsize = TextUtils.TruncateAt.END
    }
    private val title = ui.label(t("target.fullscreen"), 15, ui.text, true).apply {
        maxLines = 1
        ellipsize = TextUtils.TruncateAt.END
    }
    private val stage = FrameLayout(context)
    private val shield = View(context).apply { setBackgroundColor(Color.BLACK); isClickable = true }
    private val loading = ProgressBar(context)
    private val unavailable = ui.action(t("status.no_video"), ui.panel, ui.text, onTap = chooseWindow)
    private var aspect = 0f
    private val keys = ui.row().apply { pad(8, 5) }
    private val shortcuts = HorizontalScrollView(context).apply {
        addView(keys)
        setBackgroundColor(ui.panel)
        isHorizontalScrollBarEnabled = false
        visibility = View.GONE
    }
    private val modifiers = mutableMapOf<Int, Button>()
    private val mode = ui.icon(Symbol.TOUCH, t("mode.touch")) { switchMode() }
    private val toggle = ui.icon(Symbol.SHORTCUTS, t("btn.shortcuts")) {
        showShortcuts(!shortcuts.isVisible)
    }
    var displayModes: DisplayModesInfo? = null
    var displayScale: DisplayScaleInfo? = null

    init {
        val top = ui.row().apply {
            setBackgroundColor(ui.panel)
            pad(6, 0)
            val target = ui.row().apply {
                minimumHeight = context.dp(48)
                background = ui.feedback(Color.TRANSPARENT, 12)
                place(ui.image(Symbol.WINDOWS, ui.text, 20), 36, 32)
                place(title, 0, weight = 1f)
                isFocusable = true
                contentDescription = t("btn.windows")
                setOnClickListener { chooseWindow() }
            }
            place(target, 0, weight = 1f)
            place(badge, WRAP_CONTENT, start = 8)
            place(ui.icon(Symbol.CLOSE, t("btn.disconnect"), ui.destructive) { disconnect() }, 48, 48)
        }
        view.place(top)
        // Resize the actual input surface so letterboxed areas never send remote clicks.
        stage.addView(surface, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT, Gravity.CENTER))
        stage.addView(shield, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        stage.addView(loading, FrameLayout.LayoutParams(context.dp(32), context.dp(32), Gravity.CENTER))
        stage.addView(unavailable, FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.CENTER))
        stage.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ -> fitSurface() }
        view.place(stage, MATCH_PARENT, 0, 1f)
        waitForVideo()
        val keyMap = listOf("Esc" to 0x29, "Tab" to 0x2b, "Ctrl" to 0xe0, "Alt" to 0xe2,
            "Cmd" to 0xe3, "Shift" to 0xe1, "←" to 0x50, "↑" to 0x52, "↓" to 0x51, "→" to 0x4f)
        keyMap.forEach { (name, code) ->
            val button = ui.action(name, ui.field, ui.text) {
                if (code in modifiers) {
                    val key = modifiers.getValue(code)
                    val down = !key.isSelected
                    key.isSelected = down
                    key.background = ui.feedback(if (down) ui.primary else ui.field, 12)
                    press(code, down)
                } else {
                    press(code, true)
                    press(code, false)
                }
            }
            if (code >= 0xe0) modifiers[code] = button
            keys.place(button, WRAP_CONTENT, start = 6)
        }
        view.place(shortcuts)
        val tools = ui.row().apply {
            setBackgroundColor(ui.panel)
            gravity = Gravity.CENTER
            pad(6, 2)
            place(ui.icon(Symbol.KEYBOARD, t("btn.ime")) { inputText() }, 0, 48, 1f)
            place(toggle, 0, 48, 1f)
            place(mode, 0, 48, 1f)
            place(ui.icon(Symbol.MOUSE, t("btn.right_click")) { surface.sendRightClickAtCursor() }, 0, 48, 1f)
            place(ui.icon(Symbol.MORE, t("btn.more")) { showMenu() }, 0, 48, 1f)
        }
        view.place(tools)
        // On landscape phones use one bar. Keep the SurfaceView attached during rotation.
        view.addOnLayoutChangeListener { _, left, topY, right, bottom, _, _, _, _ ->
            val compact = right - left >= context.dp(568) && bottom - topY < context.dp(500)
            if (compact && tools.parent !== top) {
                view.removeView(tools)
                top.addView(tools, top.childCount - 1, LinearLayout.LayoutParams(context.dp(276), WRAP_CONTENT))
            } else if (!compact && tools.parent === top) {
                top.removeView(tools)
                view.place(tools)
            }
        }
        setTrackpad(surface.trackpadMode)
    }

    fun setTrackpad(trackpad: Boolean) {
        surface.trackpadMode = trackpad
        mode.contentDescription = t(if (trackpad) "mode.trackpad" else "mode.touch")
        mode.tooltipText = mode.contentDescription
        mode.setImageDrawable(ui.image(if (trackpad) Symbol.PAD else Symbol.TOUCH,
            if (trackpad) ui.blue else ui.text, 23).drawable)
    }

    fun waitForVideo(failed: Boolean = false) {
        loading.isVisible = !failed
        unavailable.isVisible = failed
        // Keep the decoder surface alive but obscure the previous window while switching.
        shield.isVisible = true
    }

    fun setVideoSize(width: Int, height: Int) {
        if (width <= 0 || height <= 0) return
        aspect = width.toFloat() / height
        fitSurface()
        shield.isVisible = false
        loading.isVisible = false
        unavailable.isVisible = false
    }

    private fun fitSurface() {
        if (aspect <= 0 || stage.width == 0 || stage.height == 0) return
        val width = minOf(stage.width, (stage.height * aspect).roundToInt()).coerceAtLeast(1)
        val height = minOf(stage.height, (stage.width / aspect).roundToInt()).coerceAtLeast(1)
        if (surface.layoutParams.width != width || surface.layoutParams.height != height) {
            surface.layoutParams = FrameLayout.LayoutParams(width, height, Gravity.CENTER)
        }
    }

    fun setTarget(name: String?) {
        title.text = name ?: t("target.fullscreen")
    }

    fun releaseModifiers() {
        modifiers.forEach { (hid, button) ->
            if (button.isSelected) press(hid, false)
            button.isSelected = false
            button.background = ui.feedback(ui.field, 12)
        }
    }

    fun showShortcuts(visible: Boolean) {
        if (!visible) releaseModifiers()
        shortcuts.isVisible = visible
        toggle.setColorFilter(if (visible) ui.blue else ui.text)
        toggle.isSelected = visible
    }

    fun reset() {
        showShortcuts(false)
        setTarget(null)
        waitForVideo()
        badge.text = t("status.connected")
        displayModes = null
        displayScale = null
    }

    private fun showMenu() {
        val items = mutableListOf(t("btn.clipboard") to clipboard)
        displayModes?.let { info ->
            items += (t("btn.res") + " · " + info.currentWidth + "×" + info.currentHeight) to resolution
        }
        displayScale?.let { info ->
            items += (t("btn.scale") + " · " + info.currentScalePct + "%") to scale
        }
        items += t("btn.settings") to preferences
        AlertDialog.Builder(context)
            .setItems(items.map { it.first }.toTypedArray()) { _, index -> items[index].second() }
            .setNegativeButton(t("btn.cancel"), null)
            .show()
    }
}
