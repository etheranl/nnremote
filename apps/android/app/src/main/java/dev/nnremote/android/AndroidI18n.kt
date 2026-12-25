package dev.nnremote.android

import android.content.Context
import java.util.Locale

enum class AndroidLangPref(val code: String) {
    AUTO("auto"),
    EN("en"),
    ZH_CN("zh-CN"),
    RU("ru"),
    FR("fr");

    companion object {
        fun fromCode(raw: String?): AndroidLangPref = when (raw?.lowercase()) {
            "en" -> EN
            "zh-cn", "zh" -> ZH_CN
            "ru" -> RU
            "fr" -> FR
            else -> AUTO
        }
    }
}

enum class AndroidResolvedLang { EN, ZH_CN, RU, FR }

/**
 * Android 4-language runtime i18n (English primary, Simplified Chinese, Russian, French).
 * Defaults to the system language with English fallback, persisted via SharedPreferences.
 */
class AndroidI18n(context: Context) {
    private val prefs = context.getSharedPreferences("nnremote_prefs", Context.MODE_PRIVATE)

    var pref: AndroidLangPref
        get() = AndroidLangPref.fromCode(prefs.getString("language", "auto"))
        set(value) {
            prefs.edit().putString("language", value.code).apply()
        }

    fun resolved(): AndroidResolvedLang = when (pref) {
        AndroidLangPref.EN -> AndroidResolvedLang.EN
        AndroidLangPref.ZH_CN -> AndroidResolvedLang.ZH_CN
        AndroidLangPref.RU -> AndroidResolvedLang.RU
        AndroidLangPref.FR -> AndroidResolvedLang.FR
        AndroidLangPref.AUTO -> detectSystem()
    }

    private fun detectSystem(): AndroidResolvedLang {
        val lang = Locale.getDefault().language.lowercase()
        return when {
            lang.startsWith("zh") -> AndroidResolvedLang.ZH_CN
            lang.startsWith("ru") -> AndroidResolvedLang.RU
            lang.startsWith("fr") -> AndroidResolvedLang.FR
            else -> AndroidResolvedLang.EN
        }
    }

    fun languageOptions(): List<String> = listOf(
        t("lang.auto"),
        "English",
        "简体中文",
        "Русский",
        "Français"
    )

    fun policyOptions(): List<String> = listOf(
        t("policy.public_p2p"),
        t("policy.lan_tailnet"),
        t("policy.tailnet"),
        t("policy.wan")
    )

    fun t(key: String): String {
        val r = resolved()
        return table[r]?.get(key) ?: table[AndroidResolvedLang.EN]?.get(key) ?: key
    }

    companion object {
        private val table: Map<AndroidResolvedLang, Map<String, String>> = mapOf(
            AndroidResolvedLang.EN to mapOf(
                "lang.auto" to "System Default",
                "subtitle" to "Ultra-low-latency native P2P remote control · LAN / Tailscale / Relay",
                "policy.public_p2p" to "Auto P2P Hole-Punch (Recommended)",
                "policy.lan_tailnet" to "LAN + Tailscale (No Internet)",
                "policy.tailnet" to "Tailscale Only",
                "policy.wan" to "Self-Hosted Internet Relay (WAN)",
                "hint.relay" to "Self-hosted relay URL (optional, WAN mode only)",
                "hint.ticket" to "Paste one-time pairing ticket (nnr1:...)",
                "btn.scan_qr" to "Scan QR",
                "btn.connect" to "Connect Host",
                "status.ready" to "Status: Ready",
                "section.saved" to "Paired Computers (1-Tap Reconnect)",
                "btn.reconnect" to "Reconnect",
                "section.host" to "\nHost Mode (Share This Android Screen)",
                "btn.host_start" to "Start Host",
                "btn.host_stop" to "Stop Host",
                "badge.connected" to "Connected",
                "btn.windows" to "Windows",
                "btn.scale" to "Scale",
                "dialog.scale" to "Windows Display Scale",
                "scale.rec" to "Recommended",
                "btn.res" to "Res",
                "dialog.res" to "Remote Resolution",
                "res.match_client" to "Match This Screen",
                "res.restore" to "Restore Native",
                "mode.touch" to "Direct",
                "mode.trackpad" to "Trackpad",
                "btn.clipboard" to "Clipboard",
                "btn.disconnect" to "Disconnect",
                "btn.right_click" to "Right Click",
                "btn.ime" to "Type Text",
                "dialog.windows" to "Switch Remote Target",
                "target.fullscreen" to "Full Screen (Main Display)",
                "dialog.clipboard" to "Shared Clipboard",
                "dialog.send" to "Send",
                "dialog.cancel" to "Cancel",
                "dialog.ime" to "Text Input (IME)",
                "hint.ime" to "Type text to send to remote cursor",
                "toast.cam_perm" to "Camera permission needed for QR scan (or paste ticket)",
                "host.running" to "Android Host started (enable Accessibility for touch control)"
            ),
            AndroidResolvedLang.ZH_CN to mapOf(
                "lang.auto" to "跟随系统语言",
                "subtitle" to "超低延迟原生 P2P 远程控制 · 局域网 / Tailscale / 自建中继",
                "policy.public_p2p" to "自动公网打洞（推荐 · 免配置）",
                "policy.lan_tailnet" to "仅局域网 + Tailscale（无外网）",
                "policy.tailnet" to "仅系统 Tailscale",
                "policy.wan" to "自建公网中继（私有部署）",
                "hint.relay" to "自建中继 URL（仅 WAN 模式可选）",
                "hint.ticket" to "粘贴 Host 一次性配对票据 (nnr1:...)",
                "btn.scan_qr" to "扫码配对",
                "btn.connect" to "连接远端电脑",
                "status.ready" to "状态：就绪",
                "section.saved" to "已配对电脑（一键免票据重连）",
                "btn.reconnect" to "重连",
                "section.host" to "\n被控端模式（共享本机屏幕）",
                "btn.host_start" to "启动被控端",
                "btn.host_stop" to "停止被控端",
                "badge.connected" to "已连接",
                "btn.windows" to "窗口",
                "btn.scale" to "缩放",
                "dialog.scale" to "Windows 显示缩放倍率",
                "scale.rec" to "推荐",
                "btn.res" to "分辨率",
                "dialog.res" to "远端显示器分辨率",
                "res.match_client" to "自适应本机屏幕",
                "res.restore" to "恢复原分辨率",
                "mode.touch" to "直触",
                "mode.trackpad" to "触控板",
                "btn.clipboard" to "剪贴板",
                "btn.disconnect" to "断开",
                "btn.right_click" to "右键",
                "btn.ime" to "输入文本",
                "dialog.windows" to "切换远端目标",
                "target.fullscreen" to "整屏桌面（主显示器）",
                "dialog.clipboard" to "双向剪贴板",
                "dialog.send" to "发送到远端",
                "dialog.cancel" to "取消",
                "dialog.ime" to "输入法提交",
                "hint.ime" to "输入中英文文本提交至远端光标处",
                "toast.cam_perm" to "需要相机权限才能扫码配对，也可直接粘贴票据",
                "host.running" to "Android 被控端已启动（如需触控注入请开启无障碍服务）"
            ),
            AndroidResolvedLang.RU to mapOf(
                "lang.auto" to "Язык системы",
                "subtitle" to "Сверхбыстрое P2P-управление · LAN / Tailscale / Ретранслятор",
                "policy.public_p2p" to "Авто P2P-проброс (рекомендуется)",
                "policy.lan_tailnet" to "Только LAN + Tailscale",
                "policy.tailnet" to "Только Tailscale",
                "policy.wan" to "Свой ретранслятор (WAN)",
                "hint.relay" to "URL ретранслятора (необязательно)",
                "hint.ticket" to "Вставьте одноразовый код (nnr1:...)",
                "btn.scan_qr" to "Сканировать QR",
                "btn.connect" to "Подключиться",
                "status.ready" to "Статус: Готово",
                "section.saved" to "Сохранённые компьютеры (в 1 клик)",
                "btn.reconnect" to "Подключить",
                "section.host" to "\nРежим Host (показать экран телефона)",
                "btn.host_start" to "Запустить Host",
                "btn.host_stop" to "Остановить",
                "badge.connected" to "Подключено",
                "btn.windows" to "Окна",
                "btn.scale" to "Масштаб",
                "dialog.scale" to "Масштаб Windows",
                "scale.rec" to "рек.",
                "btn.res" to "Экран",
                "dialog.res" to "Разрешение хоста",
                "res.match_client" to "Под этот экран",
                "res.restore" to "Исходное",
                "mode.touch" to "Касание",
                "mode.trackpad" to "Трекпад",
                "btn.clipboard" to "Буфер",
                "btn.disconnect" to "Выйти",
                "btn.right_click" to "ПКМ",
                "btn.ime" to "Текст",
                "dialog.windows" to "Выбор удалённого окна",
                "target.fullscreen" to "Весь экран (основной)",
                "dialog.clipboard" to "Общий буфер обмена",
                "dialog.send" to "Отправить",
                "dialog.cancel" to "Отмена",
                "dialog.ime" to "Ввод текста",
                "hint.ime" to "Введите текст для отправки",
                "toast.cam_perm" to "Нужен доступ к камере для QR (или вставьте код)",
                "host.running" to "Android Host запущен"
            ),
            AndroidResolvedLang.FR to mapOf(
                "lang.auto" to "Langue du système",
                "subtitle" to "Contrôle P2P ultra-fluide · LAN / Tailscale / Relais",
                "policy.public_p2p" to "P2P Auto Internet (recommandé)",
                "policy.lan_tailnet" to "LAN + Tailscale uniquement",
                "policy.tailnet" to "Tailscale uniquement",
                "policy.wan" to "Relais auto-hébergé (WAN)",
                "hint.relay" to "URL du relais (optionnel, mode WAN)",
                "hint.ticket" to "Collez le ticket unique (nnr1:...)",
                "btn.scan_qr" to "Scanner QR",
                "btn.connect" to "Connecter",
                "status.ready" to "Statut : Prêt",
                "section.saved" to "Ordinateurs enregistrés (1 clic)",
                "btn.reconnect" to "Reconnecter",
                "section.host" to "\nMode Hôte (partager cet écran Android)",
                "btn.host_start" to "Démarrer Hôte",
                "btn.host_stop" to "Arrêter Hôte",
                "badge.connected" to "Connecté",
                "btn.windows" to "Fenêtres",
                "btn.scale" to "Échelle",
                "dialog.scale" to "Échelle Windows",
                "scale.rec" to "rec.",
                "btn.res" to "Rés.",
                "dialog.res" to "Résolution distante",
                "res.match_client" to "Adapter à l'écran",
                "res.restore" to "Origine",
                "mode.touch" to "Direct",
                "mode.trackpad" to "Pavé",
                "btn.clipboard" to "Presse-papiers",
                "btn.disconnect" to "Quitter",
                "btn.right_click" to "Clic droit",
                "btn.ime" to "Texte",
                "dialog.windows" to "Choisir une fenêtre",
                "target.fullscreen" to "Plein écran (principal)",
                "dialog.clipboard" to "Presse-papiers partagé",
                "dialog.send" to "Envoyer",
                "dialog.cancel" to "Annuler",
                "dialog.ime" to "Saisie de texte",
                "hint.ime" to "Saisissez le texte à envoyer",
                "toast.cam_perm" to "Caméra requise pour QR (ou collez le ticket)",
                "host.running" to "Hôte Android démarré"
            )
        )
    }
}
