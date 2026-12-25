import Foundation

public enum NNIOSLanguagePref: String, CaseIterable, Identifiable {
    case auto = "auto"
    case en = "en"
    case zhCn = "zh-CN"
    case ru = "ru"
    case fr = "fr"

    public var id: String { rawValue }

    @MainActor
    public func label(using i18n: NNIOSI18n) -> String {
        switch self {
        case .auto: return i18n.t("lang.auto")
        case .en: return "English"
        case .zhCn: return "简体中文"
        case .ru: return "Русский"
        case .fr: return "Français"
        }
    }
}

public enum NNIOSResolvedLanguage: String {
    case en = "en"
    case zhCn = "zh-CN"
    case ru = "ru"
    case fr = "fr"

    public static func detectSystem() -> NNIOSResolvedLanguage {
        for tag in Locale.preferredLanguages {
            let lower = tag.lowercased()
            if lower.hasPrefix("zh") { return .zhCn }
            if lower.hasPrefix("ru") { return .ru }
            if lower.hasPrefix("fr") { return .fr }
            if lower.hasPrefix("en") { return .en }
        }
        return .en
    }
}

@MainActor
public final class NNIOSI18n: ObservableObject {
    private static let storageKey = "dev.nnremote.ios.language"

    @Published public var pref: NNIOSLanguagePref {
        didSet {
            UserDefaults.standard.set(pref.rawValue, forKey: Self.storageKey)
        }
    }

    public init() {
        if let saved = UserDefaults.standard.string(forKey: Self.storageKey),
           let parsed = NNIOSLanguagePref(rawValue: saved) {
            self.pref = parsed
        } else {
            self.pref = .auto
        }
    }

    public var resolved: NNIOSResolvedLanguage {
        switch pref {
        case .auto: return NNIOSResolvedLanguage.detectSystem()
        case .en: return .en
        case .zhCn: return .zhCn
        case .ru: return .ru
        case .fr: return .fr
        }
    }

    public func policyName(_ p: NNIOSNetworkPolicy) -> String {
        switch p {
        case .publicP2P: return t("policy.public_p2p")
        case .lanAndTailnet: return t("policy.lan_tailnet")
        case .tailnetOnly: return t("policy.tailnet")
        case .allowSelfHostedWan: return t("policy.wan")
        }
    }

    public func t(_ key: String) -> String {
        if let val = Self.table[resolved]?[key] { return val }
        return Self.table[.en]?[key] ?? key
    }

    private static let table: [NNIOSResolvedLanguage: [String: String]] = [
        .en: [
            "lang.auto": "System Default",
            "lang.label": "Language",
            "section.network": "Network & Language",
            "policy.label": "Network Mode",
            "policy.public_p2p": "Auto P2P Hole-Punch (Recommended)",
            "policy.lan_tailnet": "LAN + Tailscale (No Internet)",
            "policy.tailnet": "Tailscale Only",
            "policy.wan": "Self-Hosted Relay (WAN)",
            "relay.placeholder": "Self-hosted relay URL (optional)",
            "clipboard.sync": "Clipboard Sync",
            "section.pair": "First-Time Pairing (QR or Ticket)",
            "btn.scan_qr": "Scan QR",
            "btn.connect": "Connect",
            "section.saved": "Paired Computers (1-Tap Reconnect)",
            "btn.reconnect": "Reconnect",
            "section.status": "Status",
            "status.ready": "Ready",
            "status.disconnected": "Disconnected",
            "status.connect_failed": "Connection failed — check ticket or network mode",
            "status.reconnect_failed": "Reconnect failed (Host offline or revoked)",
            "target.fullscreen": "Full Screen",
            "target.fullscreen_primary": "Full Screen (Main Display)",
            "picker.title": "Choose Remote Window",
            "btn.refresh": "Refresh",
            "clip.title": "Shared Clipboard",
            "clip.send": "Send to Remote Computer",
            "mode.trackpad": "Trackpad",
            "mode.touch": "Direct",
            "btn.clipboard": "Clipboard",
            "btn.scale": "Scale",
            "scale.rec": "Recommended",
            "res.match_client": "Match This Screen",
            "res.restore": "Restore Native",
            "btn.disconnect": "Disconnect",
            "btn.keyboard": "Keyboard",
            "btn.right_click": "Right Click",
        ],
        .zhCn: [
            "lang.auto": "跟随系统",
            "lang.label": "语言",
            "section.network": "网络与语言",
            "policy.label": "传输策略",
            "policy.public_p2p": "自动公网打洞（推荐 · 免配置）",
            "policy.lan_tailnet": "仅局域网 + Tailscale",
            "policy.tailnet": "仅系统 Tailscale",
            "policy.wan": "自建公网中继",
            "relay.placeholder": "自建中继 URL（可选）",
            "clipboard.sync": "双向剪贴板同步",
            "section.pair": "首次配对（扫码或粘贴票据）",
            "btn.scan_qr": "扫码配对",
            "btn.connect": "连接 Host",
            "section.saved": "已配对电脑（一键免票据重连）",
            "btn.reconnect": "重连",
            "section.status": "状态",
            "status.ready": "就绪",
            "status.disconnected": "未连接",
            "status.connect_failed": "连接失败：请检查票据或当前网络策略",
            "status.reconnect_failed": "重连失败（主机离线或授权已撤销）",
            "target.fullscreen": "整屏桌面",
            "target.fullscreen_primary": "整屏桌面（主显示器）",
            "picker.title": "选择远端窗口",
            "btn.refresh": "刷新",
            "clip.title": "双向剪贴板",
            "clip.send": "发送到远端剪贴板",
            "mode.trackpad": "触控板",
            "mode.touch": "直触",
            "btn.clipboard": "剪贴板",
            "btn.scale": "缩放",
            "scale.rec": "推荐",
            "res.match_client": "自适应本机屏幕",
            "res.restore": "恢复原分辨率",
            "btn.disconnect": "断开",
            "btn.keyboard": "键盘",
            "btn.right_click": "右键",
        ],
        .ru: [
            "lang.auto": "Как в системе",
            "lang.label": "Язык",
            "section.network": "Сеть и язык",
            "policy.label": "Режим сети",
            "policy.public_p2p": "Авто P2P-проброс (рекомендуется)",
            "policy.lan_tailnet": "Только LAN + Tailscale",
            "policy.tailnet": "Только Tailscale",
            "policy.wan": "Свой ретранслятор (WAN)",
            "relay.placeholder": "URL ретранслятора (необязательно)",
            "clipboard.sync": "Общий буфер обмена",
            "section.pair": "Подключение (QR или код)",
            "btn.scan_qr": "Сканировать QR",
            "btn.connect": "Подключить",
            "section.saved": "Сохранённые компьютеры",
            "btn.reconnect": "Войти",
            "section.status": "Статус",
            "status.ready": "Готово",
            "status.disconnected": "Не подключено",
            "status.connect_failed": "Ошибка подключения — проверьте код или сеть",
            "status.reconnect_failed": "Ошибка переподключения",
            "target.fullscreen": "Весь экран",
            "target.fullscreen_primary": "Весь экран (основной)",
            "picker.title": "Выбор окна",
            "btn.refresh": "Обновить",
            "clip.title": "Буфер обмена",
            "clip.send": "Отправить на компьютер",
            "mode.trackpad": "Трекпад",
            "mode.touch": "Касание",
            "btn.clipboard": "Буфер",
            "btn.scale": "Масштаб",
            "scale.rec": "рек.",
            "res.match_client": "Под этот экран",
            "res.restore": "Исходное",
            "btn.disconnect": "Выйти",
            "btn.keyboard": "Клавиатура",
            "btn.right_click": "ПКМ",
        ],
        .fr: [
            "lang.auto": "Langue du système",
            "lang.label": "Langue",
            "section.network": "Réseau et langue",
            "policy.label": "Mode réseau",
            "policy.public_p2p": "P2P Auto Internet (recommandé)",
            "policy.lan_tailnet": "LAN + Tailscale uniquement",
            "policy.tailnet": "Tailscale uniquement",
            "policy.wan": "Relais auto-hébergé (WAN)",
            "relay.placeholder": "URL du relais (optionnel)",
            "clipboard.sync": "Synchronisation presse-papiers",
            "section.pair": "Première connexion (QR ou ticket)",
            "btn.scan_qr": "Scanner QR",
            "btn.connect": "Connecter",
            "section.saved": "Ordinateurs enregistrés",
            "btn.reconnect": "Reconnecter",
            "section.status": "Statut",
            "status.ready": "Prêt",
            "status.disconnected": "Déconnecté",
            "status.connect_failed": "Échec — vérifiez le ticket ou le réseau",
            "status.reconnect_failed": "Échec de reconnexion",
            "target.fullscreen": "Plein écran",
            "target.fullscreen_primary": "Plein écran (principal)",
            "picker.title": "Choisir une fenêtre",
            "btn.refresh": "Actualiser",
            "clip.title": "Presse-papiers partagé",
            "clip.send": "Envoyer à l'ordinateur",
            "mode.trackpad": "Pavé",
            "mode.touch": "Direct",
            "btn.clipboard": "Presse-papiers",
            "btn.scale": "Échelle",
            "scale.rec": "rec.",
            "res.match_client": "Adapter à l'écran",
            "res.restore": "Origine",
            "btn.disconnect": "Quitter",
            "btn.keyboard": "Clavier",
            "btn.right_click": "Clic droit",
        ],
    ]
}
