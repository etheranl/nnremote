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
            "section.network": "Network",
            "policy.label": "Network mode",
            "policy.public_p2p": "Automatic (recommended)",
            "policy.lan_tailnet": "LAN and Tailscale only",
            "policy.tailnet": "Tailscale only",
            "policy.wan": "Self-hosted relay",
            "relay.placeholder": "Relay URL",
            "clipboard.sync": "Sync clipboard",
            "btn.scan_qr": "Scan QR code",
            "btn.connect": "Connect",
            "section.saved": "My computers",
            "btn.reconnect": "Reconnect",
            "status.disconnected": "Disconnected",
            "status.connect_failed": "Couldn’t connect. Check the code and network settings.",
            "status.reconnect_failed": "Check that the computer is online and still allows access.",
            "target.fullscreen": "Full screen",
            "target.fullscreen_primary": "Full Screen (Main Display)",
            "picker.title": "Choose Remote Window",
            "btn.refresh": "Refresh",
            "clip.title": "Shared Clipboard",
            "clip.send": "Send to Remote Computer",
            "mode.trackpad": "Trackpad",
            "mode.touch": "Direct touch",
            "btn.clipboard": "Clipboard",
            "btn.scale": "Display scale",
            "scale.rec": "Recommended",
            "res.match_client": "Match This Screen",
            "res.restore": "Restore Native",
            "btn.disconnect": "Disconnect",
            "btn.keyboard": "Keyboard",
            "btn.right_click": "Right click",
            "home.title": "Connect to a computer",
            "home.hint": "Open NNRemote on the computer and turn on sharing.",
            "hint.ticket": "Connection code",
            "btn.paste": "Paste",
            "btn.clear": "Clear code",
            "btn.cancel": "Cancel",
            "btn.done": "Done",
            "btn.settings": "Settings",
            "btn.more": "More controls",
            "btn.shortcuts": "Shortcut keys",
            "btn.windows": "Switch window",
            "btn.res": "Resolution",
            "section.input": "Controls",
            "section.display": "Display",
            "media.fps": "Frame rate",
            "media.bitrate": "Bitrate limit",
            "media.auto": "Automatic",
            "media.cursor": "Show remote cursor",
            "status.connecting": "Connecting…",
            "status.invalid": "Enter a connection code or invitation link.",
            "status.no_clip": "No connection code on the clipboard.",
            "status.no_camera": "Camera unavailable. Paste a code instead.",
            "status.no_video": "Can’t open this view. Try another window.",
            "status.runtime": "Couldn’t start NNRemote. Reopen the app.",
            "scan.hint": "Scan the QR code on your computer",
            "mode.label": "Input mode",
            "status.connected": "Connected",
        ],
        .zhCn: [
            "lang.auto": "跟随系统",
            "lang.label": "语言",
            "section.network": "网络",
            "policy.label": "网络模式",
            "policy.public_p2p": "自动连接（推荐）",
            "policy.lan_tailnet": "仅局域网和 Tailscale",
            "policy.tailnet": "仅 Tailscale",
            "policy.wan": "自建中继",
            "relay.placeholder": "中继地址",
            "clipboard.sync": "同步剪贴板",
            "btn.scan_qr": "扫码连接",
            "btn.connect": "连接",
            "section.saved": "我的电脑",
            "btn.reconnect": "重新连接",
            "status.disconnected": "未连接",
            "status.connect_failed": "连接失败，请检查连接码和网络设置。",
            "status.reconnect_failed": "请确认电脑在线，并且仍允许你连接。",
            "target.fullscreen": "整屏桌面",
            "target.fullscreen_primary": "整屏桌面（主显示器）",
            "picker.title": "选择远端窗口",
            "btn.refresh": "刷新",
            "clip.title": "双向剪贴板",
            "clip.send": "发送到远端剪贴板",
            "mode.trackpad": "触控板",
            "mode.touch": "直接触控",
            "btn.clipboard": "剪贴板",
            "btn.scale": "显示缩放",
            "scale.rec": "推荐",
            "res.match_client": "自适应本机屏幕",
            "res.restore": "恢复原分辨率",
            "btn.disconnect": "断开连接",
            "btn.keyboard": "键盘",
            "btn.right_click": "右键",
            "home.title": "连接到电脑",
            "home.hint": "在电脑上打开 NNRemote，开启本机共享。",
            "hint.ticket": "输入连接码",
            "btn.paste": "粘贴",
            "btn.clear": "清空连接码",
            "btn.cancel": "取消",
            "btn.done": "完成",
            "btn.settings": "设置",
            "btn.more": "更多操作",
            "btn.shortcuts": "快捷键",
            "btn.windows": "切换窗口",
            "btn.res": "分辨率",
            "section.input": "控制",
            "section.display": "画面",
            "media.fps": "帧率",
            "media.bitrate": "码率上限",
            "media.auto": "自动",
            "media.cursor": "显示远端光标",
            "status.connecting": "正在连接…",
            "status.invalid": "请输入连接码或邀请链接。",
            "status.no_clip": "剪贴板中没有连接码。",
            "status.no_camera": "无法使用相机，可以粘贴连接码。",
            "status.no_video": "画面暂时不可用，请切换窗口。",
            "status.runtime": "NNRemote 启动失败，请重新打开应用。",
            "scan.hint": "扫描电脑上的二维码",
            "mode.label": "操作方式",
            "status.connected": "已连接",
        ],
        .ru: [
            "lang.auto": "Как в системе",
            "lang.label": "Язык",
            "section.network": "Сеть",
            "policy.label": "Режим сети",
            "policy.public_p2p": "Автоматически (рекомендуется)",
            "policy.lan_tailnet": "Локальная сеть и Tailscale",
            "policy.tailnet": "Только Tailscale",
            "policy.wan": "Свой ретранслятор",
            "relay.placeholder": "Адрес ретранслятора",
            "clipboard.sync": "Синхронизация буфера",
            "btn.scan_qr": "Сканировать QR-код",
            "btn.connect": "Подключиться",
            "section.saved": "Мои компьютеры",
            "btn.reconnect": "Подключиться",
            "status.disconnected": "Не подключено",
            "status.connect_failed": "Не удалось подключиться. Проверьте код и настройки сети.",
            "status.reconnect_failed": "Проверьте, что компьютер в сети и доступ разрешён.",
            "target.fullscreen": "Весь экран",
            "target.fullscreen_primary": "Весь экран (основной)",
            "picker.title": "Выбор окна",
            "btn.refresh": "Обновить",
            "clip.title": "Буфер обмена",
            "clip.send": "Отправить на компьютер",
            "mode.trackpad": "Трекпад",
            "mode.touch": "Касание",
            "btn.clipboard": "Буфер обмена",
            "btn.scale": "Масштаб",
            "scale.rec": "рек.",
            "res.match_client": "Под этот экран",
            "res.restore": "Исходное",
            "btn.disconnect": "Отключиться",
            "btn.keyboard": "Клавиатура",
            "btn.right_click": "Правая кнопка",
            "home.title": "Подключение к компьютеру",
            "home.hint": "Откройте NNRemote на компьютере и включите общий доступ.",
            "hint.ticket": "Код подключения",
            "btn.paste": "Вставить",
            "btn.clear": "Очистить код",
            "btn.cancel": "Отмена",
            "btn.done": "Готово",
            "btn.settings": "Настройки",
            "btn.more": "Другие действия",
            "btn.shortcuts": "Быстрые клавиши",
            "btn.windows": "Выбрать окно",
            "btn.res": "Разрешение",
            "section.input": "Управление",
            "section.display": "Изображение",
            "media.fps": "Частота кадров",
            "media.bitrate": "Лимит битрейта",
            "media.auto": "Авто",
            "media.cursor": "Курсор компьютера",
            "status.connecting": "Подключение…",
            "status.invalid": "Введите код или ссылку-приглашение.",
            "status.no_clip": "В буфере обмена нет кода.",
            "status.no_camera": "Камера недоступна. Вставьте код.",
            "status.no_video": "Изображение недоступно. Выберите другое окно.",
            "status.runtime": "Перезапустите NNRemote.",
            "scan.hint": "Наведите камеру на QR-код компьютера",
            "mode.label": "Режим ввода",
            "status.connected": "Подключено",
        ],
        .fr: [
            "lang.auto": "Langue du système",
            "lang.label": "Langue",
            "section.network": "Réseau",
            "policy.label": "Mode réseau",
            "policy.public_p2p": "Automatique (recommandé)",
            "policy.lan_tailnet": "Réseau local et Tailscale uniquement",
            "policy.tailnet": "Tailscale uniquement",
            "policy.wan": "Relais privé",
            "relay.placeholder": "Adresse du relais",
            "clipboard.sync": "Synchroniser le presse-papiers",
            "btn.scan_qr": "Scanner le code QR",
            "btn.connect": "Se connecter",
            "section.saved": "Mes ordinateurs",
            "btn.reconnect": "Reconnecter",
            "status.disconnected": "Déconnecté",
            "status.connect_failed": "Connexion impossible. Vérifiez le code et le réseau.",
            "status.reconnect_failed": "Vérifiez que l’ordinateur est en ligne et que l’accès est autorisé.",
            "target.fullscreen": "Plein écran",
            "target.fullscreen_primary": "Plein écran (principal)",
            "picker.title": "Choisir une fenêtre",
            "btn.refresh": "Actualiser",
            "clip.title": "Presse-papiers partagé",
            "clip.send": "Envoyer à l'ordinateur",
            "mode.trackpad": "Pavé tactile",
            "mode.touch": "Toucher direct",
            "btn.clipboard": "Presse-papiers",
            "btn.scale": "Échelle",
            "scale.rec": "rec.",
            "res.match_client": "Adapter à l'écran",
            "res.restore": "Origine",
            "btn.disconnect": "Déconnecter",
            "btn.keyboard": "Clavier",
            "btn.right_click": "Clic droit",
            "home.title": "Connexion à un ordinateur",
            "home.hint": "Ouvrez NNRemote sur l’ordinateur et activez le partage.",
            "hint.ticket": "Code de connexion",
            "btn.paste": "Coller",
            "btn.clear": "Effacer le code",
            "btn.cancel": "Annuler",
            "btn.done": "Terminé",
            "btn.settings": "Réglages",
            "btn.more": "Autres commandes",
            "btn.shortcuts": "Raccourcis",
            "btn.windows": "Changer de fenêtre",
            "btn.res": "Résolution",
            "section.input": "Commandes",
            "section.display": "Affichage",
            "media.fps": "Fréquence d’images",
            "media.bitrate": "Débit maximal",
            "media.auto": "Automatique",
            "media.cursor": "Afficher le pointeur distant",
            "status.connecting": "Connexion…",
            "status.invalid": "Saisissez un code ou un lien d’invitation.",
            "status.no_clip": "Aucun code dans le presse-papiers.",
            "status.no_camera": "Caméra indisponible. Collez un code.",
            "status.no_video": "Affichage indisponible. Choisissez une autre fenêtre.",
            "status.runtime": "Relancez NNRemote.",
            "scan.hint": "Visez le code QR de l’ordinateur",
            "mode.label": "Mode de saisie",
            "status.connected": "Connecté",
        ],
    ]
}
