package dev.nnremote.android

import android.app.AlertDialog
import android.content.Context
import android.graphics.Color
import android.text.InputType
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.EditText
import android.widget.ScrollView
import androidx.core.view.isVisible
import com.google.android.material.bottomsheet.BottomSheetBehavior
import com.google.android.material.bottomsheet.BottomSheetDialog
import com.google.android.material.switchmaterial.SwitchMaterial

internal data class MobileSettings(
    val network: Int = 0,
    val relay: String = "",
    val fps: Int = 60,
    val bitrate: Int = 0,
    val cursor: Boolean = false,
    val trackpad: Boolean = false,
    val clipboard: Boolean = true
) {
    val policy: Int get() = when (network) {
        1 -> NNCoreJni.POLICY_LAN_AND_TAILNET
        2 -> NNCoreJni.POLICY_TAILNET_ONLY
        3 -> NNCoreJni.POLICY_ALLOW_SELF_HOSTED_WAN
        else -> NNCoreJni.POLICY_PUBLIC_P2P
    }
    val relayUrl: String? get() = relay.takeIf { network == 3 && it.isNotBlank() }

    fun save(context: Context) {
        context.getSharedPreferences("nnremote_prefs", Context.MODE_PRIVATE).edit()
            .putInt("network", network).putString("relay", relay)
            .putInt("fps", fps).putInt("bitrate", bitrate)
            .putBoolean("cursor", cursor).putBoolean("trackpad", trackpad)
            .putBoolean("clipboard", clipboard).apply()
    }

    companion object {
        private val fpsOptions = listOf(30, 60, 120)
        private val bitrateOptions = listOf(0, 10, 20, 35, 50)
        fun load(context: Context): MobileSettings {
            val p = context.getSharedPreferences("nnremote_prefs", Context.MODE_PRIVATE)
            return MobileSettings(
                network = p.getInt("network", 0).coerceIn(0, 3),
                relay = p.getString("relay", "").orEmpty(),
                fps = p.getInt("fps", 60).takeIf { it in fpsOptions } ?: 60,
                bitrate = p.getInt("bitrate", 0).takeIf { it in bitrateOptions } ?: 0,
                cursor = p.getBoolean("cursor", false),
                trackpad = p.getBoolean("trackpad", false),
                clipboard = p.getBoolean("clipboard", true)
            )
        }
    }

    fun present(
        ui: MobileTheme, i18n: AndroidI18n, connected: Boolean, sharing: Boolean,
        onSave: (MobileSettings) -> Unit
    ) {
        val ctx = ui.context
        val sheet = BottomSheetDialog(ctx)
        val panel = ui.column().apply { background = ui.shape(ui.canvas, 24) }
        val header = ui.row().apply { pad(20, 9) }
        val content = ui.column().apply {
            setPadding(ctx.dp(20), 0, ctx.dp(20), ctx.dp(24))
        }
        val scroll = ScrollView(ctx).apply { addView(content) }
        panel.place(header)
        panel.place(scroll, height = WRAP_CONTENT, weight = 1f)
        fun section(key: String) = ui.column().apply {
            content.place(ui.label(i18n.t(key), 14, ui.secondary, true).apply { pad(8, 0) }, top = 20)
            background = ui.shape(ui.panel, 18)
            content.place(this, top = 7)
        }

        fun choice(
            key: String, options: List<String>, selected: Int, change: (Int) -> Unit
        ): View {
            val value = ui.label(options[selected], 14, ui.blue)
            val labels = ui.column().apply {
                place(ui.label(i18n.t(key), 16))
                place(value, top = 4)
            }
            return ui.row().apply {
                minimumHeight = ctx.dp(52)
                background = ui.feedback(Color.TRANSPARENT, 14)
                pad(16, 12)
                place(labels, 0, weight = 1f)
                place(ui.image(Symbol.NEXT, ui.secondary, 16), 20, 24, start = 8)
                isFocusable = true
                var selection = selected
                setOnClickListener {
                    AlertDialog.Builder(ctx)
                        .setTitle(i18n.t(key))
                        .setSingleChoiceItems(options.toTypedArray(), selection) { dialog, index ->
                            selection = index
                            value.text = options[index]
                            change(index)
                            dialog.dismiss()
                        }
                        .setNegativeButton(i18n.t("btn.cancel"), null)
                        .show()
                }
            }
        }

        fun toggle(key: String, initial: Boolean, change: (Boolean) -> Unit) = SwitchMaterial(ctx).apply {
            text = i18n.t(key)
            textSize = 16f
            setTextColor(ui.text)
            isChecked = initial
            switchPadding = ctx.dp(14)
            minimumHeight = ctx.dp(52)
            pad(16, 10)
            setOnCheckedChangeListener { _, value -> change(value) }
        }

        var draft = this
        var lang = i18n.pref
        val url = EditText(ctx).apply {
            setText(draft.relay)
            hint = i18n.t("relay.placeholder")
            textSize = 16f
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
            isSingleLine = true
            background = ui.shape(ui.field, 12)
            minimumHeight = ctx.dp(50)
            pad(14, 8)
            isVisible = draft.network == 3
        }
        if (!connected) {
            val network = section("section.network")
            network.place(choice("policy.label", i18n.policyOptions(), draft.network) {
                draft = draft.copy(network = it)
                url.isVisible = it == 3
            })
            network.place(url)
            if (sharing) content.place(ui.label(i18n.t("host.settings_note"), 13, ui.secondary), top = 6)
        }
        val screen = section("section.display")
        screen.place(choice("media.fps", fpsOptions.map { "$it fps" }, fpsOptions.indexOf(fps)) {
            draft = draft.copy(fps = fpsOptions[it])
        })
        val rates = bitrateOptions.map { if (it == 0) i18n.t("media.auto") else "$it Mbps" }
        screen.place(choice("media.bitrate", rates, bitrateOptions.indexOf(bitrate)) {
            draft = draft.copy(bitrate = bitrateOptions[it])
        })
        screen.place(toggle("media.cursor", cursor) { draft = draft.copy(cursor = it) })
        val control = section("section.input")
        val inputModes = listOf(i18n.t("mode.touch"), i18n.t("mode.trackpad"))
        control.place(choice("mode.label", inputModes, if (trackpad) 1 else 0) {
            draft = draft.copy(trackpad = it == 1)
        })
        if (!connected) {
            control.place(toggle("clipboard.sync", clipboard) { draft = draft.copy(clipboard = it) })
            control.place(choice("lang.label", i18n.languageOptions(), lang.ordinal) {
                lang = AndroidLangPref.entries[it]
            })
        }

        header.place(ui.label(i18n.t("btn.settings"), 22, ui.text, true), 0, weight = 1f, start = 6)
        header.place(ui.action(i18n.t("btn.done"), Color.TRANSPARENT, ui.blue) {
            val updated = draft.copy(relay = url.text.toString().trim())
            updated.save(ctx)
            i18n.pref = lang
            sheet.dismiss()
            onSave(updated)
        }, WRAP_CONTENT, align = Gravity.CENTER_VERTICAL)
        sheet.setContentView(panel)
        sheet.behavior.maxWidth = ctx.dp(580)
        sheet.window?.setSoftInputMode(android.view.WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE)
        sheet.behavior.state = BottomSheetBehavior.STATE_EXPANDED
        sheet.show()
    }
}
