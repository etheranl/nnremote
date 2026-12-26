package dev.nnremote.android

import android.content.ClipboardManager
import android.content.Context
import android.graphics.Color
import android.text.InputType
import android.text.TextUtils
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import androidx.core.view.isVisible
import androidx.core.widget.doAfterTextChanged
import com.google.android.material.switchmaterial.SwitchMaterial

internal enum class ShareState { OFF, STARTING, ACTIVE }

internal class MobileHome(
    private val ui: MobileTheme,
    private val strings: AndroidI18n,
    settings: () -> Unit,
    private val scan: () -> Unit,
    private val connect: (String) -> Unit,
    private val reconnect: (String) -> Unit,
    startShare: () -> Unit,
    stopShare: () -> Unit,
    newCode: () -> Unit,
    copy: () -> Unit
) {
    private val context = ui.context
    private fun t(key: String) = strings.t(key)
    private fun center(value: String, size: Int, color: Int, bold: Boolean = false) =
        ui.label(value, size, color, bold).apply { gravity = Gravity.CENTER }

    val view = ui.column().apply { setBackgroundColor(ui.canvas) }
    private val scroll = ScrollView(context).apply { isFillViewport = true }
    private val content = ui.column().apply { pad(20, 18) }
    private val panels = ui.column()
    private val first = ui.column()
    private val pairing = ui.card()
    private val saved = ui.column()
    private val host = ui.card()
    private val back = ui.icon(Symbol.BACK, t("btn.back"), ui.blue) { showShare(false) }
    private val gear = ui.icon(Symbol.GEAR, t("btn.settings"), ui.blue) { hideKeyboard(); settings() }
    private val shareTitle = ui.label(t("section.host"), 16, ui.text, true)
    private val shareEntry = ui.row().apply {
        background = ui.feedback(ui.panel, 18)
        pad(16, 17)
        place(ui.image(Symbol.PHONE), 25, 26)
        place(shareTitle, 0, weight = 1f, start = 12)
        place(ui.image(Symbol.NEXT, ui.secondary, 16), 20, 22)
        isFocusable = true
        setOnClickListener { showShare(true) }
    }
    private val hostActions = ui.column()
    private val viewOnly = SwitchMaterial(context).apply {
        text = t("host.read_only")
        setTextColor(ui.text)
        textSize = 16f
        minimumHeight = context.dp(48)
        switchPadding = context.dp(12)
        pad(5, 8)
    }
    var readOnly: Boolean
        get() = viewOnly.isChecked
        set(value) { viewOnly.isChecked = value }
    private val timer = center("", 14, ui.secondary).apply {
        typeface = android.graphics.Typeface.MONOSPACE
    }
    private var renderedCode: String? = null
    private val start = ui.action(t("btn.host_start"), onTap = startShare)
    private val stop = ui.action(t("btn.host_stop"), ui.field, ui.destructive, onTap = stopShare)
    private val newTicket = ui.action(t("btn.new_code"), ui.field, ui.blue, onTap = newCode)
    private val copyTicket = ui.action(t("btn.copy"), onTap = copy)
    private val hostNote = center("", 14, ui.secondary)
    private val hostProgress = ProgressBar(context)
    private val hostError = center("", 14, ui.destructive)
    private val hostInput = center(t("host.input"), 13, ui.secondary)
    private val hostIcon = badge(Symbol.PHONE, false)
    private val hostTitle = center(t("section.host"), 22, ui.text, true)
    private val qr = ImageView(context).apply {
        contentDescription = t("host.code")
        setBackgroundColor(Color.WHITE)
        adjustViewBounds = true
        scaleType = ImageView.ScaleType.FIT_CENTER
    }
    private val request = ui.column()
    private val progress = ui.column()
    private val error = center("", 14, ui.destructive).apply {
        accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
    }
    private val illustration = badge(Symbol.DISPLAY, true)
    private val hint = center(t("home.hint"), 15, ui.secondary)
    private val code = EditText(context).apply {
        this.hint = t("hint.ticket")
        setTextColor(ui.text)
        setHintTextColor(ui.secondary)
        background = null
        textSize = 16f
        isSingleLine = true
        inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        imeOptions = EditorInfo.IME_ACTION_GO or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
        importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO
        setPadding(context.dp(14), context.dp(8), 0, context.dp(8))
        minimumHeight = context.dp(50)
        setOnEditorActionListener { _, actionId, _ ->
            if (actionId == EditorInfo.IME_ACTION_GO) { submit(); true } else false
        }
    }
    private val paste = ui.action(t("btn.paste"), Color.TRANSPARENT, ui.blue) {
        val clipboard = context.getSystemService(ClipboardManager::class.java)
        val value = clipboard?.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.text?.toString()
        if (value != null && value.contains("nnr1:")) {
            code.setText(value.trim())
            hideKeyboard()
        } else message("status.no_clip")
    }
    private val clear = ui.icon(Symbol.CLOSE, t("btn.clear"), ui.secondary) { code.text.clear() }
    private val go = ui.icon(Symbol.SEND, t("btn.connect"), ui.blue) { submit() }
    private val entry = ui.row().apply {
        background = ui.shape(ui.field, 14)
        place(code, 0, weight = 1f)
        place(paste, WRAP_CONTENT)
        place(clear, 48, 48)
        place(go, 48, 48)
    }
    private var hasHosts = false
    private var busy = false
    var showingShare = false
        private set

    init {
        val top = ui.row().apply {
            pad(8, 4)
            place(back, 48, 48)
            place(ImageView(context).apply { setImageResource(R.mipmap.ic_launcher) }, 26, 26, start = 6)
            place(ImageView(context).apply {
                setImageResource(R.drawable.ic_nnremote_wordmark)
                scaleType = ImageView.ScaleType.FIT_START
                contentDescription = "NNRemote"
            }, 118, 20, start = 9)
            place(android.view.View(context), 0, weight = 1f)
            place(gear, 48, 48)
        }
        view.place(top)
        view.place(scroll, MATCH_PARENT, 0, 1f)
        scroll.addView(content, FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        content.place(panels, align = Gravity.CENTER_HORIZONTAL)
        panels.place(first)
        panels.place(saved)
        first.place(pairing)
        first.place(shareEntry, top = 16)
        pairing.place(illustration, 78, 78, align = Gravity.CENTER_HORIZONTAL)
        pairing.place(center(t("home.title"), 22, ui.text, true), top = 14)
        pairing.place(hint, top = 7)
        pairing.place(request, top = 22)
        val scanButton = ui.row().apply {
            background = ui.feedback(ui.primary, 14)
            gravity = Gravity.CENTER
            minimumHeight = context.dp(52)
            pad(14, 13)
            place(ui.image(Symbol.SCAN, Color.WHITE), 24, 24)
            place(center(t("btn.scan_qr"), 17, Color.WHITE, true), WRAP_CONTENT, start = 8)
            isFocusable = true
            setOnClickListener { hideKeyboard(); message(null); scan() }
            accessibilityDelegate = object : View.AccessibilityDelegate() {
                override fun onInitializeAccessibilityNodeInfo(v: View, info: android.view.accessibility.AccessibilityNodeInfo) {
                    super.onInitializeAccessibilityNodeInfo(v, info)
                    info.className = "android.widget.Button"
                }
            }
        }
        request.place(scanButton)
        request.place(entry, top = 12)
        request.place(error, top = 14)
        progress.place(ProgressBar(context), 30, 30, align = Gravity.CENTER_HORIZONTAL)
        progress.place(center(t("status.connecting"), 15, ui.secondary), top = 12)
        pairing.place(progress, top = 22)
        content.place(host, align = Gravity.CENTER_HORIZONTAL)
        host.place(hostIcon, 78, 78, align = Gravity.CENTER_HORIZONTAL)
        host.place(hostTitle, top = 12)
        host.place(hostNote, top = 10)
        host.place(hostProgress, 32, 32, top = 20, align = Gravity.CENTER_HORIZONTAL)
        host.place(qr, 220, 220, top = 16, align = Gravity.CENTER_HORIZONTAL)
        hostActions.place(copyTicket)
        hostActions.place(newTicket, top = 8)
        host.place(timer, top = 8)
        host.place(hostActions, top = 14)
        host.place(viewOnly, top = 16)
        host.place(start, top = 10)
        host.place(stop, top = 10)
        host.place(hostInput, top = 14)
        host.place(hostError, top = 12)
        content.isFocusableInTouchMode = true
        content.requestFocus()
        code.doAfterTextChanged { updateCode(); message(null) }
        code.setOnFocusChangeListener { _, focused ->
            entry.background = ui.shape(ui.field, 14).apply {
                if (focused) setStroke(context.dp(2), ui.blue)
            }
            updateLayout()
        }
        view.addOnLayoutChangeListener { _, l, t, r, b, oldL, oldT, oldR, oldB ->
            if (r - l != oldR - oldL || b - t != oldB - oldT) updateLayout()
        }
        updateCode()
        showShare(false)
        showProgress(false)
        updateShare(ShareState.OFF, null, null)
    }

    private fun badge(icon: Symbol, withScan: Boolean): View = FrameLayout(context).apply {
        addView(ui.image(icon, ui.text, 34).apply { background = ui.shape(ui.field, 20) },
            FrameLayout.LayoutParams(context.dp(74), context.dp(74), Gravity.CENTER))
        if (withScan) {
            addView(ui.image(Symbol.SCAN, Color.WHITE, 19).apply { background = ui.shape(ui.primary, 9) },
                FrameLayout.LayoutParams(context.dp(30), context.dp(30), Gravity.END or Gravity.BOTTOM))
        }
    }

    private fun updateCode() {
        paste.isVisible = code.text.isEmpty()
        clear.isVisible = !paste.isVisible
        go.isVisible = !paste.isVisible
    }

    private fun updateLayout() {
        val measured = view.width.takeIf { it > 0 } ?: context.resources.displayMetrics.widthPixels
        val width = (measured - context.dp(40)).coerceAtLeast(1)
        val split = width >= context.dp(710) && hasHosts && context.resources.configuration.fontScale < 1.4f
        val single = minOf(width, context.dp(460))
        val compact = hasHosts || code.hasFocus()
        val short = context.resources.configuration.screenHeightDp < 490
        val small = short || context.resources.configuration.fontScale >= 1.35f
        // Leave both entry points within reach on landscape phones.
        content.pad(20, if (short) 6 else 18)
        pairing.pad(22, if (short) 12 else 28)
        shareEntry.pad(16, if (short) 12 else 17)
        illustration.isVisible = !compact && !small
        hostIcon.isVisible = start.isVisible && !small
        hint.isVisible = !compact && !short
        content.gravity = if (showingShare || !hasHosts || split) Gravity.CENTER else Gravity.TOP or Gravity.CENTER_HORIZONTAL
        panels.orientation = if (split) LinearLayout.HORIZONTAL else LinearLayout.VERTICAL
        panels.layoutParams = LinearLayout.LayoutParams(if (split) minOf(width, context.dp(940)) else single, WRAP_CONTENT)
        val w = if (split) 0 else MATCH_PARENT
        val weight = if (split) 1f else 0f
        first.layoutParams = LinearLayout.LayoutParams(w, WRAP_CONTENT, weight)
        saved.layoutParams = LinearLayout.LayoutParams(w, WRAP_CONTENT, weight).apply {
            marginStart = if (split) context.dp(20) else 0
            topMargin = if (split) 0 else context.dp(22)
        }
        saved.isVisible = hasHosts && !busy
        host.layoutParams = LinearLayout.LayoutParams(single, WRAP_CONTENT)
        (qr.layoutParams as LinearLayout.LayoutParams).also {
            it.width = minOf(context.dp(220), (single - context.dp(44)).coerceAtLeast(1))
            it.height = it.width
        }
    }

    fun showShare(visible: Boolean) {
        hideKeyboard()
        showingShare = visible
        host.isVisible = visible
        back.isVisible = visible
        panels.isVisible = !visible
        scroll.scrollTo(0, 0)
        updateLayout()
    }

    fun updateShare(state: ShareState, ticket: String?, failure: String?) {
        val sharing = state == ShareState.ACTIVE
        val idle = state == ShareState.OFF
        shareTitle.text = t(if (sharing) "host.running" else if (idle) "section.host" else "host.starting")
        shareTitle.setTextColor(if (sharing) ui.destructive else ui.text)
        hostTitle.text = shareTitle.text
        start.isVisible = idle
        stop.isVisible = !idle
        stop.text = t(if (sharing) "btn.host_stop" else "btn.cancel")
        viewOnly.isVisible = idle
        hostInput.isVisible = sharing && !readOnly && NNRemoteAccessibilityService.instance == null
        timer.isVisible = sharing && ticket != null
        hostActions.isVisible = sharing
        hostProgress.isVisible = state == ShareState.STARTING
        hostNote.text = when {
            idle -> t("host.hint")
            !sharing -> ""
            ticket == null -> t("host.expired")
            else -> t("host.code")
        }
        hostNote.isVisible = hostNote.text.isNotEmpty()
        copyTicket.isVisible = sharing && !ticket.isNullOrBlank()
        val next = ticket.takeIf { sharing }
        if (next != renderedCode) {
            renderedCode = next
            qr.setImageBitmap(next?.let { QrScanActivity.renderQrBitmap(it, context.dp(220)) })
        }
        qr.isVisible = next != null && qr.drawable != null
        updateLayout()
        hostError.accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        hostError.isVisible = failure != null
        hostError.text = failure?.let(::t)
    }

    fun updateCountdown(seconds: Long) {
        val suffix = renderedCode?.takeLast(6) ?: return
        val remaining = "%02d:%02d".format(java.util.Locale.ROOT, seconds / 60, seconds % 60)
        timer.text = context.getString(R.string.code_countdown, suffix, remaining)
    }

    fun updateHosts(hosts: List<KnownHostRecord>) {
        hasHosts = hosts.isNotEmpty()
        saved.removeAllViews()
        saved.place(ui.label(t("section.saved"), 17, ui.text, true).apply { pad(8, 0) })
        val list = ui.column().apply { background = ui.shape(ui.panel, 20) }
        hosts.forEachIndexed { index, host ->
            if (index != 0) list.place(View(context).apply { setBackgroundColor(ui.divider) }, height = 1, start = 52)
            val labels = ui.column()
            labels.place(ui.label(host.label.ifBlank { host.hostId.take(12) }, 16, ui.text, true).apply {
                maxLines = 2
                ellipsize = TextUtils.TruncateAt.END
            })
            labels.place(ui.label(host.hostId.takeLast(10), 13, ui.secondary).apply {
                typeface = android.graphics.Typeface.MONOSPACE
            }, top = 3)
            list.place(ui.row().apply {
                background = ui.feedback(Color.TRANSPARENT, 18)
                pad(16, 14)
                place(ui.image(Symbol.DISPLAY), 24, 24)
                place(labels, 0, weight = 1f, start = 12)
                place(ui.image(Symbol.UP_RIGHT, ui.blue, 20), 24, 24)
                isFocusable = true
                setOnClickListener { hideKeyboard(); reconnect(host.hostId) }
            })
        }
        saved.place(list, top = 12)
        updateLayout()
    }

    fun showProgress(value: Boolean) {
        busy = value
        request.isVisible = !value
        progress.isVisible = value
        gear.isEnabled = !value
        shareEntry.isVisible = !value
        updateLayout()
    }

    fun bindCancel(cancel: () -> Unit) {
        progress.place(ui.action(t("btn.cancel"), ui.field, ui.blue, onTap = cancel), top = 14)
    }

    fun message(key: String?) {
        error.isVisible = key != null
        error.text = key?.let(::t)
    }

    fun ticket() = code.text.toString()
    fun setTicket(value: String) { code.setText(value) }

    fun hideKeyboard() {
        context.getSystemService(InputMethodManager::class.java)?.hideSoftInputFromWindow(code.windowToken, 0)
        code.clearFocus()
    }

    private fun submit() {
        val ticket = ticket().trim()
        hideKeyboard()
        if (!ticket.contains("nnr1:")) message("status.invalid") else connect(ticket)
    }
}
