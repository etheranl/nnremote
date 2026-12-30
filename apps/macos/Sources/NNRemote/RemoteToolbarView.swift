import AppKit
import NNRemoteCore

/// 远端桌面窗口原生 macOS 标题栏工具栏（`toolbarStyle = .unifiedCompact`）：
/// - 菜单项（分辨率 / DPI 缩放 / 画面适配）采用无边框原生工具栏样式：静息透明、悬停浮现胶囊底色、宽度紧贴当前文案；
/// - 状态开关（HDR / 4:4:4 / HUD）采用三态高区分度胶囊（未选中：弱化描边与次级文字；已开启生效：系统强调色实心胶囊+纯白文字；待生效/紧凑：半透明强调色+强调色描边）；
/// - 严格跟随 macOS 浅色/深色外观与系统强调色（`NSColor.controlAccentColor`）。
@MainActor
final class RemoteTitlebarToolbarView: NSView {
    enum ToggleVisualState: Equatable {
        case off
        case pending
        case active
    }

    private final class MenuPillControl: NSView {
        private let iconView = NSImageView()
        private let titleField = NSTextField(labelWithString: "")
        private let chevronView = NSImageView()
        private let stack = NSStackView()
        private var trackingArea: NSTrackingArea?
        private var isHovered = false
        private var isPressed = false
        var isEnabled: Bool = true {
            didSet { updateAppearance() }
        }
        var menuProvider: (() -> NSMenu?)?

        init() {
            super.init(frame: .zero)
            wantsLayer = true
            layer?.cornerRadius = 12
            translatesAutoresizingMaskIntoConstraints = false

            iconView.symbolConfiguration = NSImage.SymbolConfiguration(pointSize: 11.5, weight: .medium)
            iconView.setContentHuggingPriority(.required, for: .horizontal)

            titleField.font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .medium)
            titleField.lineBreakMode = .byTruncatingTail
            titleField.setContentHuggingPriority(.required, for: .horizontal)
            titleField.setContentCompressionResistancePriority(.required, for: .horizontal)

            chevronView.image = NSImage(
                systemSymbolName: "chevron.down",
                accessibilityDescription: nil
            )?.withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 8.5, weight: .semibold))
            chevronView.setContentHuggingPriority(.required, for: .horizontal)

            stack.orientation = .horizontal
            stack.alignment = .centerY
            stack.spacing = 4
            stack.edgeInsets = NSEdgeInsets(top: 0, left: 9, bottom: 0, right: 8)
            stack.translatesAutoresizingMaskIntoConstraints = false
            stack.addArrangedSubview(iconView)
            stack.addArrangedSubview(titleField)
            stack.addArrangedSubview(chevronView)
            addSubview(stack)

            NSLayoutConstraint.activate([
                heightAnchor.constraint(equalToConstant: 24),
                stack.leadingAnchor.constraint(equalTo: leadingAnchor),
                stack.trailingAnchor.constraint(equalTo: trailingAnchor),
                stack.topAnchor.constraint(equalTo: topAnchor),
                stack.bottomAnchor.constraint(equalTo: bottomAnchor),
            ])
            updateAppearance()
        }

        required init?(coder: NSCoder) { fatalError() }

        func configure(symbol: String, title: String, toolTip: String) {
            iconView.image = NSImage(systemSymbolName: symbol, accessibilityDescription: title)?
                .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 11.5, weight: .medium))
            titleField.stringValue = title
            self.toolTip = toolTip
            invalidateIntrinsicContentSize()
            updateAppearance()
        }

        override func updateTrackingAreas() {
            super.updateTrackingAreas()
            if let ta = trackingArea { removeTrackingArea(ta) }
            let ta = NSTrackingArea(
                rect: bounds,
                options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect],
                owner: self,
                userInfo: nil
            )
            addTrackingArea(ta)
            trackingArea = ta
        }

        override func mouseEntered(with event: NSEvent) {
            isHovered = true
            updateAppearance()
        }

        override func mouseExited(with event: NSEvent) {
            isHovered = false
            isPressed = false
            updateAppearance()
        }

        override func mouseDown(with event: NSEvent) {
            guard isEnabled else { return }
            isPressed = true
            updateAppearance()
            if let menu = menuProvider?() {
                menu.popUp(positioning: nil, at: NSPoint(x: 0, y: bounds.height + 5), in: self)
            }
            isPressed = false
            isHovered = bounds.contains(convert(window?.mouseLocationOutsideOfEventStream ?? .zero, from: nil))
            updateAppearance()
        }

        override func viewDidChangeEffectiveAppearance() {
            super.viewDidChangeEffectiveAppearance()
            updateAppearance()
        }

        private func updateAppearance() {
            effectiveAppearance.performAsCurrentDrawingAppearance {
                let bgAlpha: CGFloat
                if !isEnabled {
                    bgAlpha = 0
                } else if isPressed {
                    bgAlpha = 0.14
                } else if isHovered {
                    bgAlpha = 0.08
                } else {
                    bgAlpha = 0
                }
                layer?.backgroundColor = NSColor.labelColor.withAlphaComponent(bgAlpha).cgColor
                let alpha: CGFloat = isEnabled ? 1.0 : 0.42
                alphaValue = alpha
                iconView.contentTintColor = .secondaryLabelColor
                titleField.textColor = .labelColor
                chevronView.contentTintColor = .tertiaryLabelColor
            }
        }
    }

    private final class TogglePillControl: NSView {
        private let iconView = NSImageView()
        private let titleField = NSTextField(labelWithString: "")
        private let stack = NSStackView()
        private var trackingArea: NSTrackingArea?
        private var isHovered = false
        private var isPressed = false
        private var offSymbol: String
        private var onSymbol: String
        private let iconOnly: Bool
        var visualState: ToggleVisualState = .off {
            didSet {
                if oldValue != visualState {
                    updateAppearance()
                }
            }
        }
        var isEnabled: Bool = true {
            didSet { updateAppearance() }
        }
        var onClick: (() -> Void)?

        init(title: String?, offSymbol: String, onSymbol: String) {
            self.offSymbol = offSymbol
            self.onSymbol = onSymbol
            self.iconOnly = (title == nil || title?.isEmpty == true)
            super.init(frame: .zero)
            wantsLayer = true
            layer?.cornerRadius = 12
            translatesAutoresizingMaskIntoConstraints = false

            iconView.setContentHuggingPriority(.required, for: .horizontal)

            stack.orientation = .horizontal
            stack.alignment = .centerY
            stack.spacing = 3.5
            stack.edgeInsets = iconOnly
                ? NSEdgeInsets(top: 0, left: 0, bottom: 0, right: 0)
                : NSEdgeInsets(top: 0, left: 8.5, bottom: 0, right: 9)
            stack.translatesAutoresizingMaskIntoConstraints = false
            stack.addArrangedSubview(iconView)

            if let title, !title.isEmpty {
                titleField.stringValue = title
                titleField.font = NSFont.monospacedDigitSystemFont(ofSize: 11, weight: .semibold)
                titleField.setContentHuggingPriority(.required, for: .horizontal)
                titleField.setContentCompressionResistancePriority(.required, for: .horizontal)
                stack.addArrangedSubview(titleField)
            }
            addSubview(stack)

            var constraints: [NSLayoutConstraint] = [
                heightAnchor.constraint(equalToConstant: 24),
                stack.topAnchor.constraint(equalTo: topAnchor),
                stack.bottomAnchor.constraint(equalTo: bottomAnchor),
            ]
            if iconOnly {
                constraints.append(widthAnchor.constraint(equalToConstant: 24))
                constraints.append(stack.centerXAnchor.constraint(equalTo: centerXAnchor))
            } else {
                constraints.append(stack.leadingAnchor.constraint(equalTo: leadingAnchor))
                constraints.append(stack.trailingAnchor.constraint(equalTo: trailingAnchor))
            }
            NSLayoutConstraint.activate(constraints)
            updateAppearance()
        }

        required init?(coder: NSCoder) { fatalError() }

        override func updateTrackingAreas() {
            super.updateTrackingAreas()
            if let ta = trackingArea { removeTrackingArea(ta) }
            let ta = NSTrackingArea(
                rect: bounds,
                options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect],
                owner: self,
                userInfo: nil
            )
            addTrackingArea(ta)
            trackingArea = ta
        }

        override func mouseEntered(with event: NSEvent) {
            isHovered = true
            updateAppearance()
        }

        override func mouseExited(with event: NSEvent) {
            isHovered = false
            isPressed = false
            updateAppearance()
        }

        override func mouseDown(with event: NSEvent) {
            guard isEnabled else { return }
            isPressed = true
            updateAppearance()
        }

        override func mouseUp(with event: NSEvent) {
            let wasPressed = isPressed
            isPressed = false
            let inside = bounds.contains(convert(event.locationInWindow, from: nil))
            isHovered = inside
            updateAppearance()
            if wasPressed && inside && isEnabled {
                onClick?()
            }
        }

        override func viewDidChangeEffectiveAppearance() {
            super.viewDidChangeEffectiveAppearance()
            updateAppearance()
        }

        private func updateAppearance() {
            effectiveAppearance.performAsCurrentDrawingAppearance {
                let isDark = effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
                let symName = (visualState == .off) ? offSymbol : onSymbol
                let symWeight: NSFont.Weight = (visualState == .off) ? .medium : .semibold
                let symSize: CGFloat = iconOnly ? 12 : 10.5
                iconView.image = NSImage(systemSymbolName: symName, accessibilityDescription: titleField.stringValue)?
                    .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: symSize, weight: symWeight))

                alphaValue = isEnabled ? 1.0 : 0.40
                let accent = NSColor.controlAccentColor
                let pendingFg = isDark
                    ? (accent.blended(withFraction: 0.30, of: .white) ?? accent)
                    : accent

                switch visualState {
                case .off:
                    let bgAlpha: CGFloat = isPressed ? 0.14 : (isHovered ? 0.08 : 0.0)
                    layer?.backgroundColor = NSColor.labelColor.withAlphaComponent(bgAlpha).cgColor
                    layer?.borderWidth = iconOnly ? 0 : 0.75
                    layer?.borderColor = NSColor.labelColor.withAlphaComponent(isHovered ? 0.24 : 0.13).cgColor
                    let muted = isHovered ? NSColor.labelColor : NSColor.labelColor.withAlphaComponent(0.50)
                    iconView.contentTintColor = muted
                    titleField.textColor = muted

                case .pending:
                    let bgAlpha: CGFloat = isPressed ? 0.28 : (isHovered ? 0.24 : (isDark ? 0.20 : 0.14))
                    layer?.backgroundColor = accent.withAlphaComponent(bgAlpha).cgColor
                    layer?.borderWidth = 1.0
                    layer?.borderColor = pendingFg.withAlphaComponent(isDark ? 0.70 : 0.60).cgColor
                    iconView.contentTintColor = pendingFg
                    titleField.textColor = pendingFg

                case .active:
                    let bg = isPressed
                        ? accent.blended(withFraction: 0.18, of: .black) ?? accent
                        : (isHovered ? (accent.blended(withFraction: 0.10, of: .white) ?? accent) : accent)
                    layer?.backgroundColor = bg.cgColor
                    layer?.borderWidth = 0.5
                    layer?.borderColor = NSColor.white.withAlphaComponent(0.22).cgColor
                    iconView.contentTintColor = .white
                    titleField.textColor = .white
                }
            }
        }
    }

    private final class ToolbarDivider: NSView {
        override init(frame frameRect: NSRect) {
            super.init(frame: frameRect)
            wantsLayer = true
            translatesAutoresizingMaskIntoConstraints = false
            NSLayoutConstraint.activate([
                widthAnchor.constraint(equalToConstant: 1),
                heightAnchor.constraint(equalToConstant: 14),
            ])
            updateColor()
        }

        required init?(coder: NSCoder) { fatalError() }

        override func viewDidChangeEffectiveAppearance() {
            super.viewDidChangeEffectiveAppearance()
            updateColor()
        }

        private func updateColor() {
            effectiveAppearance.performAsCurrentDrawingAppearance {
                layer?.backgroundColor = NSColor.separatorColor.withAlphaComponent(0.55).cgColor
            }
        }
    }

    private final class PathStatusPillControl: NSView {
        private let dotView = NSView()
        private let titleField = NSTextField(labelWithString: "")
        private let chevronView = NSImageView()
        private let stack = NSStackView()
        private var trackingArea: NSTrackingArea?
        private var isHovered = false
        private var isPressed = false
        private var dotColor: NSColor = .systemGreen
        var menuProvider: (() -> NSMenu?)?
        var onClick: ((NSView) -> Void)?

        init() {
            super.init(frame: .zero)
            wantsLayer = true
            layer?.cornerRadius = 12
            translatesAutoresizingMaskIntoConstraints = false

            dotView.wantsLayer = true
            dotView.layer?.cornerRadius = 3.25
            dotView.translatesAutoresizingMaskIntoConstraints = false
            NSLayoutConstraint.activate([
                dotView.widthAnchor.constraint(equalToConstant: 6.5),
                dotView.heightAnchor.constraint(equalToConstant: 6.5),
            ])

            titleField.font = NSFont.monospacedDigitSystemFont(ofSize: 11.5, weight: .medium)
            titleField.lineBreakMode = .byTruncatingTail
            titleField.setContentHuggingPriority(.required, for: .horizontal)
            titleField.setContentCompressionResistancePriority(.required, for: .horizontal)

            chevronView.image = NSImage(
                systemSymbolName: "chevron.down",
                accessibilityDescription: nil
            )?.withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 8.0, weight: .semibold))
            chevronView.setContentHuggingPriority(.required, for: .horizontal)

            stack.orientation = .horizontal
            stack.alignment = .centerY
            stack.spacing = 5
            stack.edgeInsets = NSEdgeInsets(top: 0, left: 8, bottom: 0, right: 7)
            stack.translatesAutoresizingMaskIntoConstraints = false
            stack.addArrangedSubview(dotView)
            stack.addArrangedSubview(titleField)
            stack.addArrangedSubview(chevronView)
            addSubview(stack)

            NSLayoutConstraint.activate([
                heightAnchor.constraint(equalToConstant: 24),
                stack.leadingAnchor.constraint(equalTo: leadingAnchor),
                stack.trailingAnchor.constraint(equalTo: trailingAnchor),
                stack.topAnchor.constraint(equalTo: topAnchor),
                stack.bottomAnchor.constraint(equalTo: bottomAnchor),
            ])
            updateAppearance()
        }

        required init?(coder: NSCoder) { fatalError() }

        func configure(title: String, dotColor: NSColor, toolTip: String) {
            self.dotColor = dotColor
            titleField.stringValue = title
            self.toolTip = toolTip
            invalidateIntrinsicContentSize()
            updateAppearance()
        }

        override func updateTrackingAreas() {
            super.updateTrackingAreas()
            if let ta = trackingArea { removeTrackingArea(ta) }
            let ta = NSTrackingArea(
                rect: bounds,
                options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect],
                owner: self,
                userInfo: nil
            )
            addTrackingArea(ta)
            trackingArea = ta
        }

        override func mouseEntered(with event: NSEvent) {
            isHovered = true
            updateAppearance()
        }

        override func mouseExited(with event: NSEvent) {
            isHovered = false
            isPressed = false
            updateAppearance()
        }

        override func mouseDown(with event: NSEvent) {
            isPressed = true
            updateAppearance()
            if let onClick {
                onClick(self)
            } else if let menu = menuProvider?() {
                menu.popUp(positioning: nil, at: NSPoint(x: 0, y: bounds.height + 5), in: self)
            }
            isPressed = false
            isHovered = bounds.contains(convert(window?.mouseLocationOutsideOfEventStream ?? .zero, from: nil))
            updateAppearance()
        }

        override func viewDidChangeEffectiveAppearance() {
            super.viewDidChangeEffectiveAppearance()
            updateAppearance()
        }

        private func updateAppearance() {
            effectiveAppearance.performAsCurrentDrawingAppearance {
                let bgAlpha: CGFloat = isPressed ? 0.14 : (isHovered ? 0.08 : 0.0)
                layer?.backgroundColor = NSColor.labelColor.withAlphaComponent(bgAlpha).cgColor
                dotView.layer?.backgroundColor = dotColor.cgColor
                titleField.textColor = .labelColor
                chevronView.contentTintColor = .tertiaryLabelColor
            }
        }
    }

    private let stack = NSStackView()
    private let pathPill = PathStatusPillControl()
    private let divider0 = ToolbarDivider()
    private let resPill = MenuPillControl()
    private let scalePill = MenuPillControl()
    private let viewPill = MenuPillControl()
    private let divider1 = ToolbarDivider()
    private let hdrPill = TogglePillControl(title: "HDR", offSymbol: "sun.max", onSymbol: "sun.max.fill")
    private let c444Pill = TogglePillControl(title: "4:4:4", offSymbol: "paintpalette", onSymbol: "paintpalette.fill")
    private let divider2 = ToolbarDivider()
    private let hudPill = TogglePillControl(title: nil, offSymbol: "speedometer", onSymbol: "speedometer")

    private var cachedPathMenu: NSMenu?
    private var cachedResMenu: NSMenu?
    private var cachedScaleMenu: NSMenu?
    private var cachedViewMenu: NSMenu?
    private var resActions: [() -> Void] = []
    private var scaleChoices: [UInt32] = []
    private var lastPreferHdr: Bool = false
    private var lastPrefer444: Bool = false
    private var lastStatusColorSpace: String?
    private var lastStatusChroma: String?
    private var lastPathSummaryKey: String = ""
    private var lastI18n: NNI18n?

    var onTogglePathPopover: ((NSView) -> Void)?
    var onSelectDisplayMode: ((UInt32, UInt32, UInt32) -> Void)?
    var onMatchClientResolution: (() -> Void)?
    var onSelectDisplayScale: ((UInt32) -> Void)?
    var onSelectViewScaleMode: ((NNViewScaleMode) -> Void)?
    var onToggleHdr: (() -> Void)?
    var onToggle444: (() -> Void)?
    var onCycleOverlayMode: (() -> Void)?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        translatesAutoresizingMaskIntoConstraints = false

        stack.orientation = .horizontal
        stack.alignment = .centerY
        stack.spacing = 4
        stack.edgeInsets = NSEdgeInsets(top: 0, left: 4, bottom: 0, right: 6)
        stack.translatesAutoresizingMaskIntoConstraints = false

        pathPill.isHidden = true
        divider0.isHidden = true

        stack.addArrangedSubview(pathPill)
        stack.addArrangedSubview(divider0)
        stack.addArrangedSubview(resPill)
        stack.addArrangedSubview(scalePill)
        stack.addArrangedSubview(viewPill)
        stack.addArrangedSubview(divider1)
        stack.addArrangedSubview(hdrPill)
        stack.addArrangedSubview(c444Pill)
        stack.addArrangedSubview(divider2)
        stack.addArrangedSubview(hudPill)
        stack.setCustomSpacing(7, after: pathPill)
        stack.setCustomSpacing(7, after: divider0)
        stack.setCustomSpacing(7, after: viewPill)
        stack.setCustomSpacing(7, after: divider1)
        stack.setCustomSpacing(5, after: hdrPill)
        stack.setCustomSpacing(7, after: c444Pill)
        stack.setCustomSpacing(7, after: divider2)

        addSubview(stack)
        NSLayoutConstraint.activate([
            heightAnchor.constraint(equalToConstant: 28),
            stack.leadingAnchor.constraint(equalTo: leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: trailingAnchor),
            stack.topAnchor.constraint(equalTo: topAnchor),
            stack.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])

        pathPill.menuProvider = { [weak self] in self?.cachedPathMenu }
        pathPill.onClick = { [weak self] view in
            guard let self else { return }
            if let handler = self.onTogglePathPopover {
                handler(view)
            } else if let menu = self.cachedPathMenu {
                menu.popUp(positioning: nil, at: NSPoint(x: 0, y: view.bounds.height + 5), in: view)
            }
        }
        resPill.menuProvider = { [weak self] in self?.cachedResMenu }
        scalePill.menuProvider = { [weak self] in self?.cachedScaleMenu }
        viewPill.menuProvider = { [weak self] in self?.cachedViewMenu }
        hdrPill.onClick = { [weak self] in self?.onToggleHdr?() }
        c444Pill.onClick = { [weak self] in self?.onToggle444?() }
        hudPill.onClick = { [weak self] in self?.onCycleOverlayMode?() }
    }

    required init?(coder: NSCoder) { fatalError() }

    override var intrinsicContentSize: NSSize {
        let s = stack.fittingSize
        return NSSize(width: max(120, ceil(s.width)), height: 28)
    }

    func update(
        modes: NNDisplayModesInfo?,
        scale: NNDisplayScaleInfo?,
        viewScaleMode: NNViewScaleMode,
        preferHdr: Bool,
        prefer444: Bool,
        overlayMode: NNStatsOverlayMode,
        i18n: NNI18n,
        disabled: Bool
    ) {
        self.lastPreferHdr = preferHdr
        self.lastPrefer444 = prefer444
        self.lastI18n = i18n

        // 1. 分辨率菜单（仅在 Host 支持时显示，标签仅展示紧凑尺寸）
        if let modes, modes.supported, !modes.modes.isEmpty {
            resPill.isHidden = false
            resPill.isEnabled = !disabled
            resPill.configure(
                symbol: "display",
                title: "\(modes.current_width)×\(modes.current_height)",
                toolTip: i18n.t("ctrl.resolution")
            )
            let menu = NSMenu()
            resActions = []
            menu.addItem(.sectionHeader(title: i18n.t("ctrl.resolution")))

            let matchItem = NSMenuItem(
                title: i18n.t("ctrl.res_match_client"),
                action: #selector(handleResMenuItem(_:)),
                keyEquivalent: ""
            )
            matchItem.target = self
            matchItem.tag = resActions.count
            resActions.append { [weak self] in self?.onMatchClientResolution?() }
            menu.addItem(matchItem)

            if modes.native_width > 0 && modes.native_height > 0 {
                let restoreItem = NSMenuItem(
                    title: "\(i18n.t("ctrl.res_restore")) (\(modes.native_width)×\(modes.native_height))",
                    action: #selector(handleResMenuItem(_:)),
                    keyEquivalent: ""
                )
                restoreItem.target = self
                restoreItem.tag = resActions.count
                resActions.append { [weak self] in self?.onSelectDisplayMode?(0, 0, 0) }
                menu.addItem(restoreItem)
            }

            menu.addItem(.separator())
            for m in modes.modes.prefix(16) {
                let hz = m.refresh_hz > 0 ? "  \(m.refresh_hz) Hz" : ""
                let item = NSMenuItem(
                    title: "\(m.width)×\(m.height)\(hz)",
                    action: #selector(handleResMenuItem(_:)),
                    keyEquivalent: ""
                )
                item.target = self
                item.tag = resActions.count
                if m.width == modes.current_width && m.height == modes.current_height {
                    item.state = .on
                }
                let w = m.width, h = m.height, r = m.refresh_hz
                resActions.append { [weak self] in self?.onSelectDisplayMode?(w, h, r) }
                menu.addItem(item)
            }
            cachedResMenu = menu
        } else {
            resPill.isHidden = true
            cachedResMenu = nil
            resActions = []
        }

        // 2. Windows DPI 缩放菜单（标题仅显示 150% / 200%，取消冗余 "Scale" 与撑宽空白）
        if let scale, scale.supported, !scale.supported_scales_pct.isEmpty {
            scalePill.isHidden = false
            scalePill.isEnabled = !disabled
            scaleChoices = scale.supported_scales_pct
            scalePill.configure(
                symbol: "textformat.size",
                title: "\(scale.current_scale_pct)%",
                toolTip: i18n.t("ctrl.scale")
            )
            let menu = NSMenu()
            menu.addItem(.sectionHeader(title: i18n.t("ctrl.scale")))
            let recLabel = i18n.t("ctrl.scale_rec")
            for (idx, pct) in scale.supported_scales_pct.enumerated() {
                let suffix = pct == scale.recommended_scale_pct ? " (\(recLabel))" : ""
                let item = NSMenuItem(
                    title: "\(pct)%\(suffix)",
                    action: #selector(handleScaleMenuItem(_:)),
                    keyEquivalent: ""
                )
                item.target = self
                item.tag = idx
                if pct == scale.current_scale_pct {
                    item.state = .on
                }
                menu.addItem(item)
            }
            cachedScaleMenu = menu
        } else {
            scalePill.isHidden = true
            cachedScaleMenu = nil
            scaleChoices = []
        }

        // 3. 画面适配菜单
        let (viewSymbol, viewLabel): (String, String) = switch viewScaleMode {
        case .fit: ("aspectratio", i18n.t("view.fit"))
        case .fill: ("arrow.up.left.and.arrow.down.right", i18n.t("view.fill"))
        case .original: ("1.square", "1:1")
        }
        viewPill.configure(symbol: viewSymbol, title: viewLabel, toolTip: i18n.t("ctrl.view_mode"))
        let vMenu = NSMenu()
        vMenu.addItem(.sectionHeader(title: i18n.t("ctrl.view_mode")))
        let viewEntries: [(NNViewScaleMode, String)] = [
            (.fit, i18n.t("view.fit")),
            (.fill, i18n.t("view.fill")),
            (.original, i18n.t("view.original")),
        ]
        for (mode, title) in viewEntries {
            let item = NSMenuItem(title: title, action: #selector(handleViewMenuItem(_:)), keyEquivalent: "")
            item.target = self
            item.tag = mode.rawValue
            if mode == viewScaleMode { item.state = .on }
            vMenu.addItem(item)
        }
        cachedViewMenu = vMenu

        // 4. HDR / 4:4:4 开关状态
        hdrPill.isEnabled = !disabled
        c444Pill.isEnabled = !disabled
        refreshToggleStates()

        // 5. 性能看板按钮三态（隐藏=静息，紧凑=强调描边，详细=实心强调）
        updateOverlayMode(overlayMode, i18n: i18n)
        layoutSubtreeIfNeeded()
        invalidateIntrinsicContentSize()
    }

    func updateConnectionPath(policy: NNNetworkPolicy, paths: [NNPathSnapshot], i18n: NNI18n) {
        guard let sel = paths.first(where: { $0.is_selected }) ?? paths.first else {
            if !pathPill.isHidden {
                pathPill.isHidden = true
                divider0.isHidden = true
                cachedPathMenu = nil
                lastPathSummaryKey = ""
                invalidateIntrinsicContentSize()
            }
            return
        }
        let kind = NNConnectionTransportKind.classify(isRelay: sel.is_relay, remoteAddr: sel.remote_addr)
        let rttBucket = Int((sel.rtt_ms * 10.0).rounded())
        let speedBucket = Int(sel.rx_bps / 200_000)
        let maxBwBucket = Int(sel.max_bandwidth_bps / 1_000_000)
        let summaryKey = "\(policy.rawValue)|\(sel.is_relay)|\(sel.remote_addr)|\(rttBucket)|\(speedBucket)|\(maxBwBucket)|\(paths.count)|\(i18n.resolved.rawValue)"
        guard summaryKey != lastPathSummaryKey else { return }
        lastPathSummaryKey = summaryKey

        let isAuto = (policy == .auto)
        let rttText = String(format: "%.1fms", sel.rtt_ms)
        let shortName = i18n.transportName(kind)
        let pillTitle = isAuto ? "\(i18n.t("path.auto_short")) · \(shortName) \(rttText)" : "\(shortName) \(rttText)"
        let cleanAddr = NNConnectionTransportKind.cleanRemoteAddr(sel.remote_addr)
        let dotColor: NSColor
        if sel.rtt_ms >= 80.0 {
            dotColor = .systemRed
        } else if sel.is_relay || sel.rtt_ms >= 35.0 {
            dotColor = .systemOrange
        } else {
            dotColor = .systemGreen
        }
        let tipPrefix = isAuto ? i18n.t("path.auto_selected") : i18n.t("path.active_path")
        let speedStr = sel.rx_bps > 0 ? " · ↓\(formatBitrateBps(sel.rx_bps))" : ""
        let maxBw = sel.max_bandwidth_bps > 0 ? sel.max_bandwidth_bps : sel.protocol_cap_bps
        let maxBwStr = maxBw > 0 ? " · ≤\(formatBitrateBps(maxBw))" : ""
        pathPill.configure(
            title: pillTitle,
            dotColor: dotColor,
            toolTip: "\(tipPrefix)：\(shortName) · \(rttText)\(speedStr)\(maxBwStr) · \(cleanAddr)\n\(i18n.t("path.toolbar_tip"))"
        )
        pathPill.isHidden = false
        divider0.isHidden = false

        let menu = NSMenu()
        menu.autoenablesItems = false
        menu.addItem(.sectionHeader(title: "\(i18n.t("path.mode_prefix"))：\(i18n.policyName(policy))"))

        let activeItem = NSMenuItem(
            title: "\(tipPrefix)：\(shortName) · \(String(format: "%.1f ms", sel.rtt_ms))",
            action: nil,
            keyEquivalent: ""
        )
        activeItem.state = .on
        activeItem.isEnabled = false
        menu.addItem(activeItem)

        let addrItem = NSMenuItem(
            title: "\(i18n.t("path.addr_prefix"))：\(cleanAddr)",
            action: nil,
            keyEquivalent: ""
        )
        addrItem.isEnabled = false
        menu.addItem(addrItem)

        if !paths.isEmpty {
            menu.addItem(.separator())
            menu.addItem(.sectionHeader(title: i18n.t("path.candidates")))
            for p in paths {
                let pKind = NNConnectionTransportKind.classify(isRelay: p.is_relay, remoteAddr: p.remote_addr)
                let pAddr = NNConnectionTransportKind.cleanRemoteAddr(p.remote_addr)
                let item = NSMenuItem(
                    title: "\(i18n.transportName(pKind)) · \(String(format: "%.1f ms", p.rtt_ms)) · \(pAddr)",
                    action: nil,
                    keyEquivalent: ""
                )
                item.state = p.is_selected ? .on : .off
                item.isEnabled = false
                menu.addItem(item)
            }
        }
        cachedPathMenu = menu
        layoutSubtreeIfNeeded()
        invalidateIntrinsicContentSize()
    }

    func updateNegotiatedStatus(colorSpace: String?, chroma: String?) {
        guard colorSpace != lastStatusColorSpace || chroma != lastStatusChroma else { return }
        lastStatusColorSpace = colorSpace
        lastStatusChroma = chroma
        refreshToggleStates()
    }

    func updateOverlayMode(_ mode: NNStatsOverlayMode, i18n: NNI18n? = nil) {
        let loc = i18n ?? lastI18n
        switch mode {
        case .off: hudPill.visualState = .off
        case .compact: hudPill.visualState = .pending
        case .detailed: hudPill.visualState = .active
        }
        if let loc {
            hudPill.toolTip = loc.t("hud.btn_tooltip")
        }
    }

    private func refreshToggleStates() {
        let hdrLive = (lastStatusColorSpace == "hdr10_pq")
        if !lastPreferHdr {
            hdrPill.visualState = .off
            hdrPill.toolTip = lastI18n?.t("toolbar.hdr.off") ?? "HDR10 · Off"
        } else if hdrLive {
            hdrPill.visualState = .active
            hdrPill.toolTip = lastI18n?.t("toolbar.hdr.active") ?? "HDR10 · Active"
        } else {
            hdrPill.visualState = .pending
            hdrPill.toolTip = lastI18n?.t("toolbar.hdr.pending") ?? "HDR10 · Requested (enable system HDR on host display)"
        }

        let c444Live = (lastStatusChroma == "4:4:4")
        if !lastPrefer444 {
            c444Pill.visualState = .off
            c444Pill.toolTip = lastI18n?.t("toolbar.444.off") ?? "4:4:4 True Color · Off"
        } else if c444Live {
            c444Pill.visualState = .active
            c444Pill.toolTip = lastI18n?.t("toolbar.444.active") ?? "4:4:4 True Color · Active"
        } else {
            c444Pill.visualState = .pending
            c444Pill.toolTip = lastI18n?.t("toolbar.444.pending") ?? "4:4:4 True Color · Switching"
        }
    }

    @objc private func handleResMenuItem(_ sender: NSMenuItem) {
        let idx = sender.tag
        guard idx >= 0, idx < resActions.count else { return }
        resActions[idx]()
    }

    @objc private func handleScaleMenuItem(_ sender: NSMenuItem) {
        let idx = sender.tag
        guard idx >= 0, idx < scaleChoices.count else { return }
        onSelectDisplayScale?(scaleChoices[idx])
    }

    @objc private func handleViewMenuItem(_ sender: NSMenuItem) {
        guard let mode = NNViewScaleMode(rawValue: sender.tag) else { return }
        onSelectViewScaleMode?(mode)
    }
}
