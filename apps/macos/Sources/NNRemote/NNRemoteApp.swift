import AppKit
import Combine
import CoreImage
import CoreImage.CIFilterBuiltins
import SwiftUI
import UniformTypeIdentifiers
import NNRemoteCore

/// 绘制 H2 官方双窗跨框 N 单色矢量模板图标（专供 macOS 顶部菜单栏，自动适配浅/深色状态栏）。
enum TrayIconRenderer {
    static func makeH2TemplateImage() -> NSImage {
        let size = NSSize(width: 18, height: 18)
        let img = NSImage(size: size, flipped: true) { rect in
            let s = rect.width / 512.0
            guard let ctx = NSGraphicsContext.current?.cgContext else { return false }
            ctx.saveGState()
            ctx.scaleBy(x: s, y: s)
            ctx.setStrokeColor(NSColor.labelColor.cgColor)
            ctx.setLineCap(.round)
            ctx.setLineJoin(.round)

            // 后窗（右上开放边框）
            ctx.setLineWidth(38)
            let back = CGMutablePath()
            back.move(to: CGPoint(x: 204, y: 176))
            back.addLine(to: CGPoint(x: 204, y: 112))
            back.addArc(tangent1End: CGPoint(x: 204, y: 76), tangent2End: CGPoint(x: 240, y: 76), radius: 36)
            back.addLine(to: CGPoint(x: 392, y: 76))
            back.addArc(tangent1End: CGPoint(x: 428, y: 76), tangent2End: CGPoint(x: 428, y: 112), radius: 36)
            back.addLine(to: CGPoint(x: 428, y: 300))
            back.addArc(tangent1End: CGPoint(x: 428, y: 336), tangent2End: CGPoint(x: 392, y: 336), radius: 36)
            back.addLine(to: CGPoint(x: 336, y: 336))
            ctx.addPath(back)
            ctx.strokePath()

            // 前窗（左下边框）
            let front = CGMutablePath()
            front.move(to: CGPoint(x: 308, y: 232))
            front.addLine(to: CGPoint(x: 308, y: 212))
            front.addArc(tangent1End: CGPoint(x: 308, y: 176), tangent2End: CGPoint(x: 272, y: 176), radius: 36)
            front.addLine(to: CGPoint(x: 120, y: 176))
            front.addArc(tangent1End: CGPoint(x: 84, y: 176), tangent2End: CGPoint(x: 84, y: 212), radius: 36)
            front.addLine(to: CGPoint(x: 84, y: 400))
            front.addArc(tangent1End: CGPoint(x: 84, y: 436), tangent2End: CGPoint(x: 120, y: 436), radius: 36)
            front.addLine(to: CGPoint(x: 272, y: 436))
            front.addArc(tangent1End: CGPoint(x: 308, y: 436), tangent2End: CGPoint(x: 308, y: 400), radius: 36)
            front.addLine(to: CGPoint(x: 308, y: 326))
            ctx.addPath(front)
            ctx.strokePath()

            // 跨窗抽象 N 光带
            ctx.setLineWidth(42)
            let bridge = CGMutablePath()
            bridge.move(to: CGPoint(x: 162, y: 362))
            bridge.addLine(to: CGPoint(x: 162, y: 236))
            bridge.addQuadCurve(to: CGPoint(x: 184, y: 222), control: CGPoint(x: 162, y: 212))
            bridge.addLine(to: CGPoint(x: 328, y: 290))
            bridge.addQuadCurve(to: CGPoint(x: 350, y: 276), control: CGPoint(x: 350, y: 300))
            bridge.addLine(to: CGPoint(x: 350, y: 150))
            ctx.addPath(bridge)
            ctx.strokePath()

            ctx.restoreGState()
            return true
        }
        img.isTemplate = true
        return img
    }
}

/// 连入远端时的分辨率策略（对标 Parsec `Resolution` / UU 远程「自适应本机分辨率」）。
enum NNResolutionMode: String, CaseIterable, Identifiable {
    case keepHost = "keep_host"
    case matchClient = "match_client"
    case preset1080p = "1920x1080"
    case preset1440p = "2560x1440"
    case preset4k = "3840x2160"

    var id: String { rawValue }

    @MainActor
    func label(using i18n: NNI18n) -> String {
        switch self {
        case .keepHost: return i18n.t("media.res.keep_host")
        case .matchClient: return i18n.t("media.res.match_client")
        case .preset1080p: return "1920 × 1080 (FHD)"
        case .preset1440p: return "2560 × 1440 (2K)"
        case .preset4k: return "3840 × 2160 (4K)"
        }
    }
}

/// 单个远端应用窗口/显示器对应的独立原生 `NSWindow` 控制器（支持断线重连后热换绑新 `windowEpoch`、拖放传文件、Parsec 风格实时性能看板与标题栏分辨率/缩放/画面适配快捷切换）。
@MainActor
final class RemoteWindowController: NSWindowController, NSWindowDelegate {
    let videoView: MetalVideoView
    let scopeKind: NNShareScopeKind
    let targetId: UInt64
    let decoder: VideoToolboxDecoder
    let metricsTracker = StreamMetricsTracker()
    let statsModel = RemoteWindowStatsModel()
    private weak var bridge: NNControllerBridge?
    private(set) var windowEpoch: UInt64
    private let onClosed: (UInt64) -> Void
    private var onSelectDisplayScale: ((UInt32) -> Void)?
    private var onSelectDisplayMode: ((UInt32, UInt32, UInt32) -> Void)?
    private var onMatchClientResolution: (() -> Void)?
    private var onSelectViewScaleMode: ((NNViewScaleMode) -> Void)?
    private var onCycleOverlayMode: (() -> Void)?
    private var onHideOverlay: (() -> Void)?

    private var overlayHostingView: PassThroughOverlayHostingView<ParsecStatsOverlayView>?
    private var statsTimer: Timer?
    private var toolbarAccessory: NSTitlebarAccessoryViewController?
    private var resPopup: NSPopUpButton?
    private var scalePopup: NSPopUpButton?
    private var viewModePopup: NSPopUpButton?
    private var hudButton: NSButton?
    private var resActions: [() -> Void] = []
    private var scaleChoices: [UInt32] = []
    private var resizeWorkItem: DispatchWorkItem?
    private var resizeReqId: UInt64 = 0

    init(
        title: String,
        initialSize: NSSize,
        scopeKind: NNShareScopeKind,
        targetId: UInt64,
        windowEpoch: UInt64,
        geometryEpoch: UInt64,
        initialViewScaleMode: NNViewScaleMode = .fit,
        initialOverlayMode: NNStatsOverlayMode = .compact,
        initialOverlayPosition: NNStatsOverlayPosition = .topCenter,
        initialOverlayOpacity: Double = 0.80,
        i18n: NNI18n,
        bridge: NNControllerBridge,
        onFilesDropped: @escaping ([URL]) -> Void,
        onSelectDisplayScale: ((UInt32) -> Void)? = nil,
        onSelectDisplayMode: ((UInt32, UInt32, UInt32) -> Void)? = nil,
        onMatchClientResolution: (() -> Void)? = nil,
        onSelectViewScaleMode: ((NNViewScaleMode) -> Void)? = nil,
        onCycleOverlayMode: (() -> Void)? = nil,
        onHideOverlay: (() -> Void)? = nil,
        onClosed: @escaping (UInt64) -> Void
    ) {
        self.scopeKind = scopeKind
        self.targetId = targetId
        self.bridge = bridge
        self.windowEpoch = windowEpoch
        self.onSelectDisplayScale = onSelectDisplayScale
        self.onSelectDisplayMode = onSelectDisplayMode
        self.onMatchClientResolution = onMatchClientResolution
        self.onSelectViewScaleMode = onSelectViewScaleMode
        self.onCycleOverlayMode = onCycleOverlayMode
        self.onHideOverlay = onHideOverlay
        self.onClosed = onClosed
        let rect = NSRect(origin: .zero, size: initialSize)
        let view = MetalVideoView(frame: rect)
        view.autoresizingMask = [.width, .height]
        view.windowEpoch = windowEpoch
        view.geometryEpoch = geometryEpoch
        view.viewScaleMode = initialViewScaleMode
        view.onFilesDropped = onFilesDropped
        self.videoView = view

        self.statsModel.mode = initialOverlayMode
        self.statsModel.position = initialOverlayPosition
        self.statsModel.opacity = initialOverlayOpacity

        let tracker = self.metricsTracker
        self.decoder = VideoToolboxDecoder(
            onDecodedFrame: { [weak view] pb, _ in
                view?.submitPixelBuffer(pb)
            },
            onNeedsKeyFrame: { [weak bridge] in
                bridge?.requestKeyFrame(windowEpoch: windowEpoch, dueToCongestion: false)
            },
            onDecodeTimingMs: { ms in
                tracker.recordDecodedFrame(decodeMs: ms)
            }
        )

        let container = NSView(frame: rect)
        container.autoresizingMask = [.width, .height]
        container.addSubview(view)

        let overlay = PassThroughOverlayHostingView(
            rootView: ParsecStatsOverlayView(
                stats: self.statsModel,
                i18n: i18n,
                onCycleMode: { onCycleOverlayMode?() },
                onHide: { onHideOverlay?() }
            )
        )
        overlay.frame = rect
        overlay.autoresizingMask = [.width, .height]
        container.addSubview(overlay)
        self.overlayHostingView = overlay

        let win = NSWindow(
            contentRect: rect,
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        win.title = title
        win.contentView = container
        win.acceptsMouseMovedEvents = true
        win.center()
        super.init(window: win)
        win.delegate = self

        view.onInputEvent = { [weak self] ev in
            self?.bridge?.sendInput(ev)
        }

        // 每 0.5 秒采样网络遥测（网速 / RTT / 丢包 / BBR3 估测带宽）与硬件解码帧率
        self.statsTimer = Timer.scheduledTimer(withTimeInterval: 0.5, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self else { return }
                let media = self.metricsTracker.sample()
                let telemetry = self.bridge?.telemetry()
                self.statsModel.update(telemetry: telemetry, media: media)
            }
        }
    }

    func applyOverlayPrefs(mode: NNStatsOverlayMode, position: NNStatsOverlayPosition, opacity: Double) {
        statsModel.mode = mode
        statsModel.position = position
        statsModel.opacity = opacity
        updateHudButtonAppearance(mode: mode)
    }

    private func updateHudButtonAppearance(mode: NNStatsOverlayMode) {
        guard let btn = hudButton else { return }
        btn.contentTintColor = (mode == .off) ? .secondaryLabelColor : .controlAccentColor
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    /// 断线自动重连成功后，无感将既有远端窗口热绑定到新会话与新 `windowEpoch`。
    func rebind(bridge: NNControllerBridge, windowEpoch: UInt64, geometryEpoch: UInt64) {
        self.bridge = bridge
        self.windowEpoch = windowEpoch
        self.videoView.windowEpoch = windowEpoch
        self.videoView.geometryEpoch = geometryEpoch
        bridge.requestKeyFrame(windowEpoch: windowEpoch, dueToCongestion: false)
    }

    func enqueueVideoFrame(_ frame: NNReceivedVideoFrame) {
        decoder.decode(annexB: frame.data, codec: frame.codec, ptsUs: frame.ptsUs)
    }

    func requestKeyFrame() {
        bridge?.requestKeyFrame(windowEpoch: windowEpoch, dueToCongestion: false)
    }

    /// 刷新远端桌面窗口原生标题栏右侧控件：分辨率（Windows/macOS）、Windows 缩放倍率与画面适配（Fit/Fill/1:1）。
    func updateDisplayToolbar(
        modes: NNDisplayModesInfo?,
        scale: NNDisplayScaleInfo?,
        viewScaleMode: NNViewScaleMode,
        i18n: NNI18n,
        disabled: Bool = false
    ) {
        videoView.viewScaleMode = viewScaleMode
        guard let win = window else { return }

        if toolbarAccessory == nil {
            let makePopup: (Selector) -> NSPopUpButton = { sel in
                let p = NSPopUpButton(frame: NSRect(x: 0, y: 3, width: 90, height: 20), pullsDown: false)
                p.controlSize = .small
                p.font = NSFont.monospacedDigitSystemFont(ofSize: 11.5, weight: .medium)
                p.bezelStyle = .recessed
                p.target = self
                p.action = sel
                return p
            }
            let rPop = makePopup(#selector(resPopupDidChange(_:)))
            let sPop = makePopup(#selector(scalePopupDidChange(_:)))
            let vPop = makePopup(#selector(viewModePopupDidChange(_:)))
            let hBtn = NSButton(frame: NSRect(x: 0, y: 3, width: 28, height: 20))
            hBtn.bezelStyle = .recessed
            hBtn.controlSize = .small
            hBtn.image = NSImage(systemSymbolName: "speedometer", accessibilityDescription: "HUD")
            hBtn.imagePosition = .imageOnly
            hBtn.target = self
            hBtn.action = #selector(hudButtonClicked(_:))
            let container = NSView(frame: NSRect(x: 0, y: 0, width: 340, height: 26))
            container.addSubview(rPop)
            container.addSubview(sPop)
            container.addSubview(vPop)
            container.addSubview(hBtn)

            let acc = NSTitlebarAccessoryViewController()
            acc.layoutAttribute = .trailing
            acc.view = container
            win.addTitlebarAccessoryViewController(acc)
            self.toolbarAccessory = acc
            self.resPopup = rPop
            self.scalePopup = sPop
            self.viewModePopup = vPop
            self.hudButton = hBtn
        }

        guard let rPop = resPopup, let sPop = scalePopup, let vPop = viewModePopup, let hBtn = hudButton,
              let container = toolbarAccessory?.view else { return }

        var curX: CGFloat = 4

        // 1. 分辨率下拉（Host 支持时显示）
        if let modes, modes.supported, !modes.modes.isEmpty {
            rPop.isHidden = false
            rPop.removeAllItems()
            resActions = []

            let currentTitle = "\(modes.current_width)×\(modes.current_height)"
            rPop.addItem(withTitle: currentTitle)
            resActions.append({})

            rPop.menu?.addItem(.separator())
            resActions.append({})

            rPop.addItem(withTitle: i18n.t("ctrl.res_match_client"))
            resActions.append { [weak self] in self?.onMatchClientResolution?() }

            if modes.native_width > 0 && modes.native_height > 0 {
                rPop.addItem(withTitle: "\(i18n.t("ctrl.res_restore")) (\(modes.native_width)×\(modes.native_height))")
                resActions.append { [weak self] in self?.onSelectDisplayMode?(0, 0, 0) }
            }

            rPop.menu?.addItem(.separator())
            resActions.append({})

            for m in modes.modes.prefix(16) {
                let hz = m.refresh_hz > 0 ? " @\(m.refresh_hz)Hz" : ""
                let mark = (m.width == modes.current_width && m.height == modes.current_height) ? " ✓" : ""
                rPop.addItem(withTitle: "\(m.width)×\(m.height)\(hz)\(mark)")
                let w = m.width, h = m.height, r = m.refresh_hz
                resActions.append { [weak self] in self?.onSelectDisplayMode?(w, h, r) }
            }
            rPop.selectItem(at: 0)
            rPop.isEnabled = !disabled
            rPop.sizeToFit()
            let rw = max(92, rPop.frame.width + 4)
            rPop.frame = NSRect(x: curX, y: 3, width: rw, height: 20)
            curX += rw + 6
        } else {
            rPop.isHidden = true
            resActions = []
        }

        // 2. Windows DPI 缩放下拉（仅连接 Windows 时显示）
        if let scale, scale.supported, !scale.supported_scales_pct.isEmpty {
            sPop.isHidden = false
            scaleChoices = scale.supported_scales_pct
            sPop.removeAllItems()
            let prefix = i18n.t("ctrl.scale")
            let recLabel = i18n.t("ctrl.scale_rec")
            for pct in scale.supported_scales_pct {
                let suffix = pct == scale.recommended_scale_pct ? " (\(recLabel))" : ""
                sPop.addItem(withTitle: "\(prefix) \(pct)%\(suffix)")
            }
            if let selIdx = scale.supported_scales_pct.firstIndex(of: scale.current_scale_pct) {
                sPop.selectItem(at: selIdx)
            }
            sPop.isEnabled = !disabled
            sPop.sizeToFit()
            let sw = max(86, sPop.frame.width + 4)
            sPop.frame = NSRect(x: curX, y: 3, width: sw, height: 20)
            curX += sw + 6
        } else {
            sPop.isHidden = true
            scaleChoices = []
        }

        // 3. 画面适配（等比适应 / 铺满 / 1:1）
        vPop.isHidden = false
        vPop.removeAllItems()
        vPop.addItem(withTitle: i18n.t("view.fit"))
        vPop.addItem(withTitle: i18n.t("view.fill"))
        vPop.addItem(withTitle: i18n.t("view.original"))
        vPop.selectItem(at: viewScaleMode.rawValue)
        vPop.sizeToFit()
        let vw = max(64, vPop.frame.width + 4)
        vPop.frame = NSRect(x: curX, y: 3, width: vw, height: 20)
        curX += vw + 6

        // 4. Parsec 风格性能看板切换按钮（点击在 紧凑 / 详细 / 隐藏 间循环）
        hBtn.toolTip = i18n.t("hud.btn_tooltip")
        hBtn.frame = NSRect(x: curX, y: 3, width: 28, height: 20)
        updateHudButtonAppearance(mode: statsModel.mode)
        curX += 28 + 8

        container.frame = NSRect(x: 0, y: 0, width: curX, height: 26)
    }

    @objc private func hudButtonClicked(_ sender: NSButton) {
        onCycleOverlayMode?()
    }

    @objc private func resPopupDidChange(_ sender: NSPopUpButton) {
        let idx = sender.indexOfSelectedItem
        guard idx > 0, idx < resActions.count else { return }
        resActions[idx]()
        sender.selectItem(at: 0)
    }

    @objc private func scalePopupDidChange(_ sender: NSPopUpButton) {
        let idx = sender.indexOfSelectedItem
        guard idx >= 0, idx < scaleChoices.count else { return }
        onSelectDisplayScale?(scaleChoices[idx])
    }

    @objc private func viewModePopupDidChange(_ sender: NSPopUpButton) {
        if let mode = NNViewScaleMode(rawValue: sender.indexOfSelectedItem) {
            videoView.viewScaleMode = mode
            onSelectViewScaleMode?(mode)
        }
    }

    func windowDidResize(_ notification: Notification) {
        guard let win = window, scopeKind == .singleWindow else { return }
        let size = win.contentLayoutRect.size
        resizeWorkItem?.cancel()
        let work = DispatchWorkItem { [weak self] in
            guard let self, let bridge = self.bridge else { return }
            self.resizeReqId += 1
            bridge.requestResize(
                requestId: self.resizeReqId,
                windowEpoch: self.windowEpoch,
                logicalW: UInt32(max(120, size.width)),
                logicalH: UInt32(max(80, size.height))
            )
        }
        resizeWorkItem = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.2, execute: work)
    }

    func windowWillClose(_ notification: Notification) {
        statsTimer?.invalidate()
        statsTimer = nil
        decoder.invalidate()
        bridge?.unsubscribe(windowEpoch: windowEpoch)
        onClosed(windowEpoch)
    }
}

/// 二维码渲染辅助（零外部依赖，基于 macOS CoreImage）。
enum QRCodeRenderer {
    static func render(_ text: String, scale: CGFloat = 6) -> NSImage? {
        guard !text.isEmpty else { return nil }
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(text.utf8)
        filter.correctionLevel = "L"
        guard let ciImg = filter.outputImage else { return nil }
        let scaled = ciImg.transformed(by: CGAffineTransform(scaleX: scale, y: scale))
        let rep = NSCIImageRep(ciImage: scaled)
        let img = NSImage(size: rep.size)
        img.addRepresentation(rep)
        return img
    }
}

/// 主状态模型：统一管理 Host/Controller 生命周期、持久化偏好、开机自启、系统音频、加密传文件、自动重连与版本检测。
@MainActor
final class AppModel: ObservableObject, NNHostDelegate {
    private enum PrefKeys {
        static let policy = "dev.nnremote.policy"
        static let relayUrl = "dev.nnremote.relay_url"
        static let udpPort = "dev.nnremote.host_udp_port"
        static let clipboard = "dev.nnremote.clipboard_sync"
        static let audio = "dev.nnremote.audio_enabled"
        static let autoStartHost = "dev.nnremote.auto_start_host"
        static let autoReconnect = "dev.nnremote.auto_reconnect"
        static let preferH264 = "dev.nnremote.prefer_h264"
        static let ticketTtl = "dev.nnremote.ticket_ttl"
        static let openSettingsDemo = "dev.nnremote.open_settings"
        static let resolutionMode = "dev.nnremote.resolution_mode"
        static let restoreDisplayOnDisconnect = "dev.nnremote.restore_display_on_disconnect"
        static let viewScaleMode = "dev.nnremote.view_scale_mode"
        static let targetFps = "dev.nnremote.target_fps"
        static let maxBitrateMbps = "dev.nnremote.max_bitrate_mbps"
        static let showRemoteCursor = "dev.nnremote.show_remote_cursor"
        static let showHostControlBanner = "dev.nnremote.host.show_control_banner"
        static let statsOverlayMode = "dev.nnremote.hud.mode"
        static let statsOverlayPosition = "dev.nnremote.hud.position"
        static let statsOverlayOpacity = "dev.nnremote.hud.opacity"
    }

    enum SettingsTab: String, CaseIterable, Identifiable {
        case network
        case media
        case system
        case security
        var id: String { rawValue }
    }

    enum DiagSource: String, CaseIterable, Identifiable {
        case host
        case controller
        var id: String { rawValue }
    }

    @Published var policy: NNNetworkPolicy = .publicP2P {
        didSet { UserDefaults.standard.set(Int(policy.rawValue), forKey: PrefKeys.policy) }
    }
    @Published var relayUrl: String = "" {
        didSet { UserDefaults.standard.set(relayUrl, forKey: PrefKeys.relayUrl) }
    }
    @Published var hostUdpPortText: String = "" {
        didSet { UserDefaults.standard.set(hostUdpPortText, forKey: PrefKeys.udpPort) }
    }
    @Published var preferH264Only: Bool = false {
        didSet { UserDefaults.standard.set(preferH264Only, forKey: PrefKeys.preferH264) }
    }
    @Published var resolutionMode: NNResolutionMode = .keepHost {
        didSet { UserDefaults.standard.set(resolutionMode.rawValue, forKey: PrefKeys.resolutionMode) }
    }
    @Published var restoreDisplayOnDisconnect: Bool = true {
        didSet { UserDefaults.standard.set(restoreDisplayOnDisconnect, forKey: PrefKeys.restoreDisplayOnDisconnect) }
    }
    @Published var viewScaleMode: NNViewScaleMode = .fit {
        didSet {
            UserDefaults.standard.set(viewScaleMode.rawValue, forKey: PrefKeys.viewScaleMode)
            syncDisplayToolbarToOpenWindows()
        }
    }
    @Published var targetFps: UInt32 = 60 {
        didSet {
            UserDefaults.standard.set(Int(targetFps), forKey: PrefKeys.targetFps)
            pushStreamPreferencesIfConnected()
        }
    }
    @Published var maxBitrateMbps: UInt32 = 0 {
        didSet {
            UserDefaults.standard.set(Int(maxBitrateMbps), forKey: PrefKeys.maxBitrateMbps)
            pushStreamPreferencesIfConnected()
        }
    }
    @Published var showRemoteCursor: Bool = false {
        didSet {
            UserDefaults.standard.set(showRemoteCursor, forKey: PrefKeys.showRemoteCursor)
            pushStreamPreferencesIfConnected()
        }
    }
    @Published var showHostControlBanner: Bool = true {
        didSet {
            UserDefaults.standard.set(showHostControlBanner, forKey: PrefKeys.showHostControlBanner)
            hostBannerController.sync(with: self)
        }
    }
    @Published var statsOverlayMode: NNStatsOverlayMode = .compact {
        didSet {
            UserDefaults.standard.set(statsOverlayMode.rawValue, forKey: PrefKeys.statsOverlayMode)
            syncOverlayPrefsToOpenWindows()
        }
    }
    @Published var statsOverlayPosition: NNStatsOverlayPosition = .topCenter {
        didSet {
            UserDefaults.standard.set(statsOverlayPosition.rawValue, forKey: PrefKeys.statsOverlayPosition)
            syncOverlayPrefsToOpenWindows()
        }
    }
    @Published var statsOverlayOpacity: Double = 0.80 {
        didSet {
            UserDefaults.standard.set(statsOverlayOpacity, forKey: PrefKeys.statsOverlayOpacity)
            syncOverlayPrefsToOpenWindows()
        }
    }
    @Published var activeHostSessions: [NNActiveSessionInfo] = []
    @Published var ticketTtlSecs: UInt64 = 300 {
        didSet { UserDefaults.standard.set(Int(ticketTtlSecs), forKey: PrefKeys.ticketTtl) }
    }
    @Published var settingsOpenNonce: Int = 0
    @Published var settingsTab: SettingsTab = .network
    @Published var diagSource: DiagSource = .host
    @Published var diagUpdatedAt: Date?
    @Published var showZoomedQR: Bool = false
    @Published var justCopiedTicket: Bool = false
    @Published var justCopiedId: Bool = false
    @Published var hostNatDiag: NNNatDiagnostics?
    @Published var controllerNatDiag: NNNatDiagnostics?
    @Published var readOnlyTicket: Bool = false
    @Published var ticketExpiresAt: Date?
    @Published var ticketRemainingSecs: Int = 0
    @Published var ticketIssuedReadOnly: Bool = false
    @Published var clipboardSyncEnabled: Bool = true {
        didSet { UserDefaults.standard.set(clipboardSyncEnabled, forKey: PrefKeys.clipboard) }
    }
    @Published var audioEnabled: Bool = true {
        didSet {
            UserDefaults.standard.set(audioEnabled, forKey: PrefKeys.audio)
            audioPlayer.setMuted(!audioEnabled)
        }
    }
    @Published var autoStartHost: Bool = false {
        didSet { UserDefaults.standard.set(autoStartHost, forKey: PrefKeys.autoStartHost) }
    }
    @Published var launchAtLogin: Bool = false {
        didSet { MacAutoStart.setEnabled(launchAtLogin) }
    }
    @Published var autoReconnectEnabled: Bool = true {
        didSet { UserDefaults.standard.set(autoReconnectEnabled, forKey: PrefKeys.autoReconnect) }
    }

    @Published var hostRunning: Bool = false
    @Published var hostEndpointId: String = ""
    @Published var currentTicket: String = ""
    @Published var authorizedControllers: [NNAuthorizedController] = []
    @Published var statusLog: String = ""
    @Published var lastReceivedFile: NNReceivedFileInfo?
    let updater = NNAutoUpdater()
    @Published var languagePref: NNLanguagePref = .auto {
        didSet {
            i18n.pref = languagePref
            syncDisplayToolbarToOpenWindows()
        }
    }

    let i18n = NNI18n()

    @Published var ticketInput: String = "" {
        didSet {
            if !ticketInput.isEmpty {
                connectError = nil
            }
        }
    }
    @Published var clipboardTicketCandidate: String?
    @Published var knownHosts: [NNKnownHostRecord] = []
    @Published var controllerConnected: Bool = false
    @Published var isConnecting: Bool = false
    @Published var connectError: String?
    @Published var isReconnecting: Bool = false
    @Published var connectionPathBadge: String = ""
    @Published var remoteWindows: [NNRemoteWindowInfo] = []
    @Published var remoteDisplayScale: NNDisplayScaleInfo?
    @Published var remoteDisplayModes: NNDisplayModesInfo?
    @Published var isApplyingScale: Bool = false
    @Published var selectedDisplayIndex: Int = 0 {
        didSet {
            if controllerConnected && oldValue != selectedDisplayIndex {
                refreshRemoteDisplayInfo()
            }
        }
    }
    @Published var localDisplays: [NNDisplayInfo] = ScreenCapturer.listDisplays()
    @Published var permissions: MacPermissionStatus = MacPermissionStatus.current()

    private let runtime: NNRuntime? = NNRuntime()
    private var hostBridge: NNHostBridge?
    private let captureManager = MultiCaptureManager()
    private let displayManager = MacDisplayManager()
    private let hostController = MacHostController()
    private let hostClipboard = MacClipboardSync()
    private var lastHostWindowSnapshot: [NNRemoteWindowInfo] = []
    private var hostTargetFps: Int = 60
    private var hostShowRemoteCursor: Bool = false
    private var activeHostSubscriptions: [UInt64: (NNShareScopeKind, UInt64, NNVideoCodec)] = [:]

    private var controllerBridge: NNControllerBridge?
    private let ctrlClipboard = MacClipboardSync()
    private let audioPlayer = MacAudioPlayer()
    private var openRemoteWindows: [UInt64: RemoteWindowController] = [:]
    /// 脱离主线程的视频解码快路径：受锁保护的解码器镜像表 + 专属 `.userInteractive` 串行解码队列，
    /// 彻底避免视频帧经过 SwiftUI 主线程 RunLoop 排队造成 UI 卡顿与解码抖动。
    nonisolated private let videoWindowLock = NSLock()
    nonisolated(unsafe) private var videoDecoderFastMap: [UInt64: (VideoToolboxDecoder, StreamMetricsTracker)] = [:]
    nonisolated private let videoDecodeQueue = DispatchQueue(label: "dev.nnremote.video.decode", qos: .userInteractive)
    private let hostBannerController = HostSessionBannerController()
    private var hostSessionTimer: Timer?
    private var updaterCancellable: AnyCancellable?
    private var telemetryTimer: Timer?
    private var ticketCountdownTimer: Timer?
    private var activePersistedHostId: String?
    private var reconnectTask: Task<Void, Never>?
    private var connectGeneration: Int = 0

    init() {
        self.languagePref = i18n.pref
        let ud = UserDefaults.standard
        if let rawPol = ud.object(forKey: PrefKeys.policy) as? Int,
           let parsed = NNNetworkPolicy(rawValue: UInt8(rawPol)) {
            self.policy = parsed
        }
        self.relayUrl = ud.string(forKey: PrefKeys.relayUrl) ?? ""
        self.hostUdpPortText = ud.string(forKey: PrefKeys.udpPort) ?? ""
        self.preferH264Only = ud.bool(forKey: PrefKeys.preferH264)
        if let rawRes = ud.string(forKey: PrefKeys.resolutionMode),
           let parsedRes = NNResolutionMode(rawValue: rawRes) {
            self.resolutionMode = parsedRes
        }
        if ud.object(forKey: PrefKeys.restoreDisplayOnDisconnect) != nil {
            self.restoreDisplayOnDisconnect = ud.bool(forKey: PrefKeys.restoreDisplayOnDisconnect)
        }
        if ud.object(forKey: PrefKeys.viewScaleMode) != nil,
           let parsedView = NNViewScaleMode(rawValue: ud.integer(forKey: PrefKeys.viewScaleMode)) {
            self.viewScaleMode = parsedView
        }
        let savedFps = ud.integer(forKey: PrefKeys.targetFps)
        if savedFps >= 15 && savedFps <= 120 {
            self.targetFps = UInt32(savedFps)
        }
        let savedBr = ud.integer(forKey: PrefKeys.maxBitrateMbps)
        if savedBr >= 0 && savedBr <= 80 {
            self.maxBitrateMbps = UInt32(savedBr)
        }
        self.showRemoteCursor = ud.bool(forKey: PrefKeys.showRemoteCursor)
        if ud.object(forKey: PrefKeys.showHostControlBanner) != nil {
            self.showHostControlBanner = ud.bool(forKey: PrefKeys.showHostControlBanner)
        }
        if let rawHudMode = ud.string(forKey: PrefKeys.statsOverlayMode),
           let parsedHudMode = NNStatsOverlayMode(rawValue: rawHudMode) {
            self.statsOverlayMode = parsedHudMode
        }
        if let rawHudPos = ud.string(forKey: PrefKeys.statsOverlayPosition),
           let parsedHudPos = NNStatsOverlayPosition(rawValue: rawHudPos) {
            self.statsOverlayPosition = parsedHudPos
        }
        let savedHudOp = ud.double(forKey: PrefKeys.statsOverlayOpacity)
        if savedHudOp >= 0.30 && savedHudOp <= 0.98 {
            self.statsOverlayOpacity = savedHudOp
        }
        self.updaterCancellable = updater.objectWillChange.sink { [weak self] _ in
            self?.objectWillChange.send()
        }
        self.updater.attach(i18n: i18n)
        let savedTtl = ud.integer(forKey: PrefKeys.ticketTtl)
        if savedTtl >= 60 {
            self.ticketTtlSecs = UInt64(savedTtl)
        }
        if ud.bool(forKey: PrefKeys.openSettingsDemo) {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.8) { [weak self] in
                self?.openSettings(tab: .network, source: .host)
            }
        }
        if ud.object(forKey: PrefKeys.clipboard) != nil {
            self.clipboardSyncEnabled = ud.bool(forKey: PrefKeys.clipboard)
        }
        if ud.object(forKey: PrefKeys.audio) != nil {
            self.audioEnabled = ud.bool(forKey: PrefKeys.audio)
        }
        self.autoStartHost = ud.bool(forKey: PrefKeys.autoStartHost)
        self.launchAtLogin = MacAutoStart.isEnabled()
        if ud.object(forKey: PrefKeys.autoReconnect) != nil {
            self.autoReconnectEnabled = ud.bool(forKey: PrefKeys.autoReconnect)
        }
        self.audioPlayer.setMuted(!audioEnabled)
        self.statusLog = i18n.t("status.ready")
        refreshKnownHosts()

        if autoStartHost {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.4) { [weak self] in
                self?.startHost()
            }
        }
    }

    private func appSupportDir(_ sub: String) -> String {
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first!
        return base.appendingPathComponent("NNRemote/\(sub)", isDirectory: true).path
    }

    func refreshPermissions() {
        permissions = MacPermissionStatus.current()
        localDisplays = ScreenCapturer.listDisplays()
    }

    func refreshKnownHosts() {
        knownHosts = NNRuntime.loadKnownHosts(dataDir: appSupportDir("controller"))
    }

    func refreshAuthorizedControllers() {
        authorizedControllers = hostBridge?.authorizedControllers() ?? []
    }

    func revokeController(_ id: String) {
        if hostBridge?.revokeController(id: id) == true {
            refreshAuthorizedControllers()
            statusLog = "\(i18n.t("status.revoked")): \(id.prefix(12))..."
        }
    }

    func startHost() {
        guard let runtime else {
            statusLog = i18n.t("status.host_failed")
            return
        }
        stopHost()
        let hevcOk = VideoToolboxEncoder.probeHardwareSupport(codec: .hevc8BitMain)
        let parsedUdpPort = UInt16(hostUdpPortText.trimmingCharacters(in: .whitespaces)) ?? 0
        guard let bridge = NNHostBridge(
            runtime: runtime,
            dataDir: appSupportDir("host"),
            policy: policy,
            relayUrl: relayUrl.isEmpty ? nil : relayUrl,
            supportHevc8Bit: hevcOk,
            udpPort: parsedUdpPort,
            delegate: self
        ) else {
            statusLog = i18n.t("status.host_failed")
            return
        }
        self.hostBridge = bridge
        self.hostEndpointId = bridge.endpointId
        self.issueFreshTicket(on: bridge)
        self.hostRunning = true
        self.hostNatDiag = bridge.networkDiagnostics()
        self.diagUpdatedAt = Date()
        self.refreshAuthorizedControllers()
        let boundPort = hostNatDiag?.local_udp_port ?? parsedUdpPort
        self.statusLog = "\(i18n.t("status.host_started")) (HEVC=\(hevcOk ? "ON" : "H.264"), UDP :\(String(boundPort)))"

        if clipboardSyncEnabled {
            hostClipboard.start { [weak bridge] text in
                bridge?.sendClipboardText(text)
            }
        }

        hostSessionTimer?.invalidate()
        hostSessionTimer = Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.refreshActiveHostSessions()
            }
        }
        refreshActiveHostSessions()

        Task {
            let list = await hostController.listShareableWindows()
            self.lastHostWindowSnapshot = list
            bridge.updateWindows(list)
            try? await Task.sleep(nanoseconds: 1_500_000_000)
            if self.hostRunning {
                self.hostNatDiag = self.hostBridge?.networkDiagnostics()
                self.diagUpdatedAt = Date()
            }
        }
    }

    private func issueFreshTicket(on bridge: NNHostBridge) {
        let ttl = ticketTtlSecs
        let ro = readOnlyTicket
        currentTicket = bridge.issueTicket(ttlSecs: ttl, readOnly: ro) ?? ""
        ticketIssuedReadOnly = ro
        startTicketCountdown(ttl: currentTicket.isEmpty ? 0 : ttl)
    }

    private func startTicketCountdown(ttl: UInt64) {
        ticketCountdownTimer?.invalidate()
        ticketCountdownTimer = nil
        guard ttl > 0 else {
            ticketExpiresAt = nil
            ticketRemainingSecs = 0
            return
        }
        let expiry = Date().addingTimeInterval(TimeInterval(ttl))
        ticketExpiresAt = expiry
        ticketRemainingSecs = Int(ttl)
        ticketCountdownTimer = Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { [weak self] _ in
            Task { @MainActor in
                guard let self, let exp = self.ticketExpiresAt else { return }
                let rem = max(0, Int(ceil(exp.timeIntervalSinceNow)))
                self.ticketRemainingSecs = rem
                if rem == 0 {
                    self.ticketCountdownTimer?.invalidate()
                    self.ticketCountdownTimer = nil
                }
            }
        }
    }

    var isTicketExpired: Bool {
        hostRunning && (currentTicket.isEmpty || ticketRemainingSecs <= 0)
    }

    var maskedTicketPreview: String {
        guard currentTicket.count > 12 else { return currentTicket }
        return "nnr1:···\(currentTicket.suffix(6))"
    }

    var formattedCountdown: String {
        let s = max(0, ticketRemainingSecs)
        if s >= 3600 {
            return String(format: "%d:%02d:%02d", s / 3600, (s % 3600) / 60, s % 60)
        }
        return String(format: "%02d:%02d", s / 60, s % 60)
    }

    func triggerHaptic() {
        NSHapticFeedbackManager.defaultPerformer.perform(.alignment, performanceTime: .default)
    }

    func refreshHostWindows() {
        guard let bridge = hostBridge else { return }
        Task {
            let list = await hostController.listShareableWindows()
            self.lastHostWindowSnapshot = list
            bridge.updateWindows(list)
            self.refreshAuthorizedControllers()
            self.refreshActiveHostSessions()
            self.hostNatDiag = self.hostBridge?.networkDiagnostics()
            self.diagUpdatedAt = Date()
            self.localDisplays = ScreenCapturer.listDisplays()
            self.statusLog = "\(i18n.t("host.refresh_win")) (\(list.count))"
        }
    }

    func reissueTicket() {
        guard let hostBridge else { return }
        issueFreshTicket(on: hostBridge)
        triggerHaptic()
        statusLog = "\(i18n.t("card.share.new_code")) (\(ticketTtlSecs)s)"
    }

    func setShareReadOnly(_ readOnly: Bool) {
        guard readOnlyTicket != readOnly else { return }
        readOnlyTicket = readOnly
        if hostRunning {
            reissueTicket()
        }
    }

    func copyTicket() {
        guard !currentTicket.isEmpty, !isTicketExpired else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(currentTicket, forType: .string)
        triggerHaptic()
        justCopiedTicket = true
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.0) { [weak self] in
            self?.justCopiedTicket = false
        }
    }

    func copyHostEndpointId() {
        guard !hostEndpointId.isEmpty else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(hostEndpointId, forType: .string)
        triggerHaptic()
        justCopiedId = true
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.0) { [weak self] in
            self?.justCopiedId = false
        }
    }

    func refreshDiagnostics(source: DiagSource? = nil) {
        if let source {
            diagSource = source
        }
        if let hb = hostBridge {
            hostNatDiag = hb.networkDiagnostics()
        }
        if let cb = controllerBridge {
            controllerNatDiag = cb.networkDiagnostics()
        }
        diagUpdatedAt = Date()
    }

    func openSettings(tab: SettingsTab, source: DiagSource? = nil) {
        settingsTab = tab
        if let source {
            refreshDiagnostics(source: source)
        } else if tab == .network {
            refreshDiagnostics(source: hostRunning ? .host : (controllerConnected ? .controller : diagSource))
        }
        settingsOpenNonce += 1
    }

    func refreshClipboardCandidate() {
        guard !controllerConnected, !isConnecting,
              ticketInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            clipboardTicketCandidate = nil
            return
        }
        guard let raw = NSPasteboard.general.string(forType: .string)?.trimmingCharacters(in: .whitespacesAndNewlines),
              let range = raw.range(of: "nnr1:") else {
            clipboardTicketCandidate = nil
            return
        }
        let tail = String(raw[range.lowerBound...])
        let token = tail.split(whereSeparator: { $0.isWhitespace || $0 == "&" || $0 == "#" }).first.map(String.init) ?? tail
        guard token.count > 24, token != currentTicket else {
            clipboardTicketCandidate = nil
            return
        }
        clipboardTicketCandidate = token
    }

    func pasteTicketFromClipboard() {
        guard let raw = NSPasteboard.general.string(forType: .string)?.trimmingCharacters(in: .whitespacesAndNewlines),
              !raw.isEmpty else { return }
        ticketInput = raw
        clipboardTicketCandidate = nil
        connectError = nil
    }

    func connectFromClipboardCandidate() {
        guard let code = clipboardTicketCandidate else { return }
        ticketInput = code
        clipboardTicketCandidate = nil
        connectWithTicket()
    }

    func refreshActiveHostSessions() {
        let list = hostBridge?.activeSessions() ?? []
        activeHostSessions = list
        hostBannerController.sync(with: self)
    }

    func disconnectHostSession(_ sessionId: UInt64) {
        guard let hostBridge else { return }
        if hostBridge.disconnectSession(id: sessionId) {
            triggerHaptic()
            refreshActiveHostSessions()
            statusLog = i18n.t("host.active.disconnect")
        }
    }

    func cycleStatsOverlayMode() {
        statsOverlayMode = statsOverlayMode.nextMode()
    }

    func hideStatsOverlay() {
        statsOverlayMode = .off
    }

    private func syncOverlayPrefsToOpenWindows() {
        for (_, wc) in openRemoteWindows {
            wc.applyOverlayPrefs(
                mode: statsOverlayMode,
                position: statsOverlayPosition,
                opacity: statsOverlayOpacity
            )
        }
    }

    func stopHost() {
        hostSessionTimer?.invalidate()
        hostSessionTimer = nil
        activeHostSessions = []
        hostBannerController.hide()
        ticketCountdownTimer?.invalidate()
        ticketCountdownTimer = nil
        ticketExpiresAt = nil
        ticketRemainingSecs = 0
        hostClipboard.stop()
        captureManager.stopAll()
        activeHostSubscriptions.removeAll()
        displayManager.restoreAllDisplays()
        hostBridge?.stop()
        hostBridge = nil
        hostRunning = false
        hostNatDiag = nil
        currentTicket = ""
        authorizedControllers = []
    }

    func connectWithTicket() {
        let trimmed = ticketInput.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, let runtime else { return }
        disconnectController()
        connectError = nil
        clipboardTicketCandidate = nil
        isConnecting = true
        connectGeneration += 1
        let gen = connectGeneration

        let dataDir = appSupportDir("controller")
        let pol = policy
        let relay = relayUrl.isEmpty ? nil : relayUrl
        let label = Host.current().localizedName ?? "macOS-NNRemote"
        let hevcOk = VideoToolboxEncoder.probeHardwareSupport(codec: .hevc8BitMain)
        let beforeHosts = Set(knownHosts.map { $0.host_id })

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let bridge = NNControllerBridge(
                runtime: runtime,
                dataDir: dataDir,
                policy: pol,
                relayUrl: relay,
                ticket: trimmed,
                clientLabel: label,
                supportHevc8Bit: hevcOk,
                onVideoFrame: { [weak self] frame in
                    self?.dispatchIncomingVideoFrame(frame)
                },
                onClipboardText: { [weak self] text in
                    DispatchQueue.main.async {
                        guard let self, self.clipboardSyncEnabled else { return }
                        self.ctrlClipboard.applyRemoteText(text)
                    }
                },
                onCursorShape: { [weak self] shape, visible, inVideo in
                    DispatchQueue.main.async {
                        guard let self else { return }
                        for (_, wc) in self.openRemoteWindows {
                            wc.videoView.applyHardwareCursor(shape, visible: visible, capturedInVideo: inVideo)
                        }
                    }
                }
            )
            DispatchQueue.main.async {
                guard let self, self.connectGeneration == gen else {
                    bridge?.disconnect()
                    return
                }
                self.isConnecting = false
                guard let bridge else {
                    self.connectError = self.i18n.t("card.connect.error")
                    self.statusLog = self.i18n.t("status.connect_failed")
                    return
                }
                self.refreshKnownHosts()
                let newlyPaired = self.knownHosts.first(where: { !beforeHosts.contains($0.host_id) })?.host_id ?? self.knownHosts.first?.host_id
                self.activePersistedHostId = newlyPaired
                self.onControllerConnected(bridge)
            }
        }
    }

    func connectPersistedHost(_ host: NNKnownHostRecord) {
        guard let runtime else { return }
        disconnectController()
        connectError = nil
        isConnecting = true
        activePersistedHostId = host.host_id
        connectGeneration += 1
        let gen = connectGeneration

        let dataDir = appSupportDir("controller")
        let pol = policy
        let relay = relayUrl.isEmpty ? nil : relayUrl
        let label = Host.current().localizedName ?? "macOS-NNRemote"
        let hevcOk = VideoToolboxEncoder.probeHardwareSupport(codec: .hevc8BitMain)
        let hostId = host.host_id

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let bridge = NNControllerBridge(
                runtime: runtime,
                dataDir: dataDir,
                policy: pol,
                relayUrl: relay,
                persistedHostId: hostId,
                clientLabel: label,
                supportHevc8Bit: hevcOk,
                onVideoFrame: { [weak self] frame in
                    self?.dispatchIncomingVideoFrame(frame)
                },
                onClipboardText: { [weak self] text in
                    DispatchQueue.main.async {
                        guard let self, self.clipboardSyncEnabled else { return }
                        self.ctrlClipboard.applyRemoteText(text)
                    }
                },
                onCursorShape: { [weak self] shape, visible, inVideo in
                    DispatchQueue.main.async {
                        guard let self else { return }
                        for (_, wc) in self.openRemoteWindows {
                            wc.videoView.applyHardwareCursor(shape, visible: visible, capturedInVideo: inVideo)
                        }
                    }
                }
            )
            DispatchQueue.main.async {
                guard let self, self.connectGeneration == gen else {
                    bridge?.disconnect()
                    return
                }
                self.isConnecting = false
                guard let bridge else {
                    self.connectError = self.i18n.t("status.reconnect_failed")
                    self.statusLog = self.i18n.t("status.reconnect_failed")
                    return
                }
                self.onControllerConnected(bridge)
            }
        }
    }

    private func dialPersistedBridge(hostId: String) -> NNControllerBridge? {
        guard let runtime else { return nil }
        let hevcOk = VideoToolboxEncoder.probeHardwareSupport(codec: .hevc8BitMain)
        return NNControllerBridge(
            runtime: runtime,
            dataDir: appSupportDir("controller"),
            policy: policy,
            relayUrl: relayUrl.isEmpty ? nil : relayUrl,
            persistedHostId: hostId,
            clientLabel: Host.current().localizedName ?? "macOS-NNRemote",
            supportHevc8Bit: hevcOk,
            onVideoFrame: { [weak self] frame in
                self?.dispatchIncomingVideoFrame(frame)
            },
            onClipboardText: { [weak self] text in
                DispatchQueue.main.async {
                    guard let self, self.clipboardSyncEnabled else { return }
                    self.ctrlClipboard.applyRemoteText(text)
                }
            },
            onCursorShape: { [weak self] shape, visible, inVideo in
                DispatchQueue.main.async {
                    guard let self else { return }
                    for (_, wc) in self.openRemoteWindows {
                        wc.videoView.applyHardwareCursor(shape, visible: visible, capturedInVideo: inVideo)
                    }
                }
            }
        )
    }

    private func registerRemoteWindow(_ wc: RemoteWindowController, forEpoch epoch: UInt64) {
        openRemoteWindows[epoch] = wc
        videoWindowLock.lock()
        videoDecoderFastMap[epoch] = (wc.decoder, wc.metricsTracker)
        videoWindowLock.unlock()
    }

    private func unregisterRemoteWindow(forEpoch epoch: UInt64) {
        openRemoteWindows.removeValue(forKey: epoch)
        videoWindowLock.lock()
        videoDecoderFastMap.removeValue(forKey: epoch)
        videoWindowLock.unlock()
    }

    private func clearRemoteWindowRegistry() {
        openRemoteWindows.removeAll()
        videoWindowLock.lock()
        videoDecoderFastMap.removeAll()
        videoWindowLock.unlock()
    }

    nonisolated private func dispatchIncomingVideoFrame(_ frame: NNReceivedVideoFrame) {
        videoWindowLock.lock()
        let entry = videoDecoderFastMap[frame.windowEpoch]
        videoWindowLock.unlock()
        guard let (decoder, tracker) = entry else { return }
        tracker.recordIncomingFrame(
            bytes: frame.data.count,
            codec: frame.codec,
            width: frame.visibleWidth,
            height: frame.visibleHeight
        )
        videoDecodeQueue.async {
            decoder.decode(annexB: frame.data, codec: frame.codec, ptsUs: frame.ptsUs)
        }
    }

    private func onControllerConnected(_ bridge: NNControllerBridge) {
        self.controllerBridge = bridge
        self.controllerConnected = true
        self.isReconnecting = false
        _ = bridge.acquireInputLease(ttlMs: 30_000)

        let player = self.audioPlayer
        bridge.setAudioHandler { _, sampleRate, channels, ptr, count in
            player.enqueuePcm(sampleRate: sampleRate, channels: channels, samples: ptr, sampleCount: count)
        }
        bridge.setFileReceivedHandler { [weak self] info in
            DispatchQueue.main.async {
                self?.lastReceivedFile = info
                self?.statusLog = "\(self?.i18n.t("file.received") ?? "Received"): \(info.filename)"
            }
        }

        self.remoteWindows = bridge.listWindows()
        self.updatePathTelemetry()
        self.applyInitialDisplayAndStreamPreferences(on: bridge)
        self.statusLog = "\(i18n.t("status.connected")) (\(remoteWindows.count))"

        if clipboardSyncEnabled {
            ctrlClipboard.start { [weak bridge] text in
                bridge?.sendClipboardText(text)
            }
        }
        telemetryTimer?.invalidate()
        telemetryTimer = Timer.scheduledTimer(withTimeInterval: 2.0, repeats: true) { [weak self] _ in
            Task { @MainActor in
                self?.updatePathTelemetry()
            }
        }
    }

    private func updatePathTelemetry() {
        guard let bridge = controllerBridge else {
            connectionPathBadge = ""
            return
        }
        if !bridge.isAlive || !bridge.acquireInputLease(ttlMs: 30_000) {
            handleUnexpectedDisconnect()
            return
        }
        let paths = bridge.paths()
        if let sel = paths.first(where: { $0.is_selected }) ?? paths.first {
            let kind = sel.is_relay ? "Relay" : "P2P"
            connectionPathBadge = "\(kind) · \(String(format: "%.1f", sel.rtt_ms)) ms · \(sel.remote_addr)"
        }
        controllerNatDiag = bridge.networkDiagnostics()
    }

    private func handleUnexpectedDisconnect() {
        telemetryTimer?.invalidate()
        telemetryTimer = nil
        ctrlClipboard.stop()
        audioPlayer.stop()
        controllerBridge?.disconnect()
        controllerBridge = nil
        controllerConnected = false
        connectionPathBadge = ""
        controllerNatDiag = nil
        remoteDisplayScale = nil
        remoteDisplayModes = nil
        isApplyingScale = false
        syncDisplayToolbarToOpenWindows()

        guard autoReconnectEnabled, let hostId = activePersistedHostId else {
            statusLog = i18n.t("status.reconnect_failed")
            return
        }
        isReconnecting = true
        statusLog = i18n.t("ctrl.reconnecting")

        reconnectTask?.cancel()
        reconnectTask = Task { @MainActor [weak self] in
            let delays: [UInt64] = [1, 2, 4, 8, 15]
            var attempt = 0
            while !Task.isCancelled {
                guard let self, self.isReconnecting else { return }
                let delaySec = delays[min(attempt, delays.count - 1)]
                attempt += 1
                self.statusLog = "\(self.i18n.t("ctrl.reconnecting")) (#\(attempt))"
                try? await Task.sleep(nanoseconds: delaySec * 1_000_000_000)
                if Task.isCancelled || !self.isReconnecting { return }

                if let newBridge = self.dialPersistedBridge(hostId: hostId) {
                    // 无感恢复：将现有已打开的远端窗口重新订阅并热换绑新 windowEpoch
                    let existingControllers = Array(self.openRemoteWindows.values)
                    self.clearRemoteWindowRegistry()
                    self.onControllerConnected(newBridge)
                    for wc in existingControllers {
                        if let sub = newBridge.subscribe(scopeKind: wc.scopeKind, targetId: wc.targetId) {
                            wc.rebind(bridge: newBridge, windowEpoch: sub.windowEpoch, geometryEpoch: sub.geometryEpoch)
                            self.registerRemoteWindow(wc, forEpoch: sub.windowEpoch)
                        }
                    }
                    return
                }
            }
        }
    }

    func refreshRemoteWindows() {
        guard let bridge = controllerBridge else { return }
        remoteWindows = bridge.listWindows()
        refreshRemoteDisplayInfo()
    }

    private func pushStreamPreferencesIfConnected() {
        guard let bridge = controllerBridge else { return }
        let prefs = NNStreamPreferences(
            maxFps: targetFps,
            maxBitrateMbps: maxBitrateMbps,
            showRemoteCursor: showRemoteCursor
        )
        DispatchQueue.global(qos: .userInitiated).async { [weak bridge] in
            bridge?.setStreamPreferences(prefs)
        }
    }

    private func applyInitialDisplayAndStreamPreferences(on bridge: NNControllerBridge) {
        let idx = UInt32(max(0, selectedDisplayIndex))
        let resMode = resolutionMode
        let restore = restoreDisplayOnDisconnect
        let fps = targetFps
        let prefs = NNStreamPreferences(
            maxFps: targetFps,
            maxBitrateMbps: maxBitrateMbps,
            showRemoteCursor: showRemoteCursor
        )
        let clientSize = MacDisplayManager.primaryClientResolution()

        DispatchQueue.global(qos: .userInitiated).async { [weak self, weak bridge] in
            guard let bridge else { return }
            _ = bridge.setStreamPreferences(prefs)
            var modes = bridge.getDisplayModes(displayIndex: idx)
            if modes?.supported == true {
                let targetWH: (UInt32, UInt32)?
                switch resMode {
                case .keepHost: targetWH = nil
                case .matchClient: targetWH = (clientSize.width, clientSize.height)
                case .preset1080p: targetWH = (1920, 1080)
                case .preset1440p: targetWH = (2560, 1440)
                case .preset4k: targetWH = (3840, 2160)
                }
                if let (tw, th) = targetWH,
                   let updated = bridge.setDisplayMode(
                    displayIndex: idx,
                    width: tw,
                    height: th,
                    refreshHz: fps,
                    restoreOnDisconnect: restore
                   ),
                   updated.supported {
                    modes = updated
                }
            }
            let scale = bridge.getDisplayScale(displayIndex: idx)
            let wins = bridge.listWindows()
            DispatchQueue.main.async {
                guard let self, self.controllerBridge === bridge else { return }
                self.remoteDisplayModes = (modes?.supported == true) ? modes : nil
                self.remoteDisplayScale = (scale?.supported == true) ? scale : nil
                if !wins.isEmpty {
                    self.remoteWindows = wins
                }
                self.syncDisplayToolbarToOpenWindows()
            }
        }
    }

    func refreshRemoteDisplayInfo(displayIndex: UInt32? = nil) {
        guard let bridge = controllerBridge else {
            remoteDisplayScale = nil
            remoteDisplayModes = nil
            syncDisplayToolbarToOpenWindows()
            return
        }
        let idx = displayIndex ?? UInt32(max(0, selectedDisplayIndex))
        DispatchQueue.global(qos: .userInitiated).async { [weak self, weak bridge] in
            let scale = bridge?.getDisplayScale(displayIndex: idx)
            let modes = bridge?.getDisplayModes(displayIndex: idx)
            DispatchQueue.main.async {
                guard let self, self.controllerBridge === bridge else { return }
                self.remoteDisplayScale = (scale?.supported == true) ? scale : nil
                self.remoteDisplayModes = (modes?.supported == true) ? modes : nil
                self.syncDisplayToolbarToOpenWindows()
            }
        }
    }

    func applyRemoteDisplayMode(width: UInt32, height: UInt32, refreshHz: UInt32 = 0, displayIndex: UInt32? = nil) {
        guard let bridge = controllerBridge, !isApplyingScale else { return }
        let idx = displayIndex ?? remoteDisplayModes?.display_index ?? UInt32(max(0, selectedDisplayIndex))
        let restore = restoreDisplayOnDisconnect
        let hz = refreshHz == 0 ? targetFps : refreshHz
        isApplyingScale = true
        syncDisplayToolbarToOpenWindows()
        DispatchQueue.global(qos: .userInitiated).async { [weak self, weak bridge] in
            let updated = bridge?.setDisplayMode(
                displayIndex: idx,
                width: width,
                height: height,
                refreshHz: hz,
                restoreOnDisconnect: restore
            )
            let scale = bridge?.getDisplayScale(displayIndex: idx)
            let wins = bridge?.listWindows()
            DispatchQueue.main.async {
                guard let self, self.controllerBridge === bridge else { return }
                self.isApplyingScale = false
                if let updated, updated.supported {
                    self.remoteDisplayModes = updated
                    self.remoteDisplayScale = (scale?.supported == true) ? scale : self.remoteDisplayScale
                    if let wins { self.remoteWindows = wins }
                    self.triggerHaptic()
                    self.statusLog = "\(self.i18n.t("status.res_updated")) \(updated.current_width)×\(updated.current_height)"
                    for (_, wc) in self.openRemoteWindows {
                        wc.requestKeyFrame()
                    }
                    self.syncDisplayToolbarToOpenWindows()
                } else {
                    self.statusLog = self.i18n.t("status.res_failed")
                    self.refreshRemoteDisplayInfo(displayIndex: idx)
                }
            }
        }
    }

    func matchClientResolutionNow(displayIndex: UInt32? = nil) {
        let size = MacDisplayManager.primaryClientResolution()
        applyRemoteDisplayMode(width: size.width, height: size.height, refreshHz: targetFps, displayIndex: displayIndex)
    }

    func applyRemoteDisplayScale(_ scalePct: UInt32, displayIndex: UInt32? = nil) {
        guard let bridge = controllerBridge, !isApplyingScale else { return }
        let idx = displayIndex ?? remoteDisplayScale?.display_index ?? UInt32(max(0, selectedDisplayIndex))
        isApplyingScale = true
        syncDisplayToolbarToOpenWindows()
        DispatchQueue.global(qos: .userInitiated).async { [weak self, weak bridge] in
            let updated = bridge?.setDisplayScale(displayIndex: idx, scalePct: scalePct)
            let windows = (updated?.supported == true) ? bridge?.listWindows() : nil
            DispatchQueue.main.async {
                guard let self, self.controllerBridge === bridge else { return }
                self.isApplyingScale = false
                if let updated, updated.supported {
                    self.remoteDisplayScale = updated
                    if let windows {
                        self.remoteWindows = windows
                    }
                    self.triggerHaptic()
                    self.statusLog = "\(self.i18n.t("status.scale_updated")) \(updated.current_scale_pct)%"
                    for (_, wc) in self.openRemoteWindows {
                        wc.requestKeyFrame()
                    }
                    self.syncDisplayToolbarToOpenWindows()
                } else {
                    self.statusLog = self.i18n.t("status.scale_failed")
                    self.refreshRemoteDisplayInfo(displayIndex: idx)
                }
            }
        }
    }

    private func syncDisplayToolbarToOpenWindows() {
        for (_, wc) in openRemoteWindows {
            wc.updateDisplayToolbar(
                modes: remoteDisplayModes,
                scale: remoteDisplayScale,
                viewScaleMode: viewScaleMode,
                i18n: i18n,
                disabled: isApplyingScale
            )
        }
    }

    func openRemoteWindow(_ info: NNRemoteWindowInfo) {
        let prefCodec: NNVideoCodec? = preferH264Only ? .h264_8Bit : nil
        guard let bridge = controllerBridge,
              let sub = bridge.subscribe(scopeKind: .singleWindow, targetId: info.window_id, preferredCodec: prefCodec) else {
            statusLog = "订阅远端窗口失败"
            return
        }
        let size = NSSize(
            width: max(360, min(1440, Int(info.logical_rect.width))),
            height: max(240, min(900, Int(info.logical_rect.height)))
        )
        let wc = RemoteWindowController(
            title: "\(i18n.t("window.remote_prefix")) \(info.title)",
            initialSize: size,
            scopeKind: .singleWindow,
            targetId: info.window_id,
            windowEpoch: sub.windowEpoch,
            geometryEpoch: sub.geometryEpoch,
            initialViewScaleMode: viewScaleMode,
            initialOverlayMode: statsOverlayMode,
            initialOverlayPosition: statsOverlayPosition,
            initialOverlayOpacity: statsOverlayOpacity,
            i18n: i18n,
            bridge: bridge,
            onFilesDropped: { [weak self] urls in
                self?.sendFiles(urls)
            },
            onSelectDisplayScale: { [weak self] pct in
                self?.applyRemoteDisplayScale(pct)
            },
            onSelectDisplayMode: { [weak self] w, h, hz in
                self?.applyRemoteDisplayMode(width: w, height: h, refreshHz: hz)
            },
            onMatchClientResolution: { [weak self] in
                self?.matchClientResolutionNow()
            },
            onSelectViewScaleMode: { [weak self] mode in
                self?.viewScaleMode = mode
            },
            onCycleOverlayMode: { [weak self] in
                self?.cycleStatsOverlayMode()
            },
            onHideOverlay: { [weak self] in
                self?.hideStatsOverlay()
            },
            onClosed: { [weak self] epoch in
                self?.unregisterRemoteWindow(forEpoch: epoch)
            }
        )
        wc.updateDisplayToolbar(
            modes: remoteDisplayModes,
            scale: remoteDisplayScale,
            viewScaleMode: viewScaleMode,
            i18n: i18n,
            disabled: isApplyingScale
        )
        registerRemoteWindow(wc, forEpoch: sub.windowEpoch)
        wc.showWindow(nil)
        statusLog = "Window opened (\(sub.codec), active=\(openRemoteWindows.count))"
    }

    func openFullDisplay(displayIndex: Int? = nil) {
        let idx = displayIndex ?? selectedDisplayIndex
        let prefCodec: NNVideoCodec? = preferH264Only ? .h264_8Bit : nil
        guard let bridge = controllerBridge,
              let sub = bridge.subscribe(scopeKind: .display, targetId: UInt64(max(0, idx)), preferredCodec: prefCodec) else {
            statusLog = "订阅整屏桌面失败"
            return
        }
        let suffix = idx > 0 ? " #\(idx + 1)" : ""
        let wc = RemoteWindowController(
            title: "\(i18n.t("window.full_screen"))\(suffix)",
            initialSize: NSSize(width: 1280, height: 800),
            scopeKind: .display,
            targetId: UInt64(max(0, idx)),
            windowEpoch: sub.windowEpoch,
            geometryEpoch: sub.geometryEpoch,
            initialViewScaleMode: viewScaleMode,
            initialOverlayMode: statsOverlayMode,
            initialOverlayPosition: statsOverlayPosition,
            initialOverlayOpacity: statsOverlayOpacity,
            i18n: i18n,
            bridge: bridge,
            onFilesDropped: { [weak self] urls in
                self?.sendFiles(urls)
            },
            onSelectDisplayScale: { [weak self] pct in
                self?.applyRemoteDisplayScale(pct, displayIndex: UInt32(max(0, idx)))
            },
            onSelectDisplayMode: { [weak self] w, h, hz in
                self?.applyRemoteDisplayMode(width: w, height: h, refreshHz: hz, displayIndex: UInt32(max(0, idx)))
            },
            onMatchClientResolution: { [weak self] in
                self?.matchClientResolutionNow(displayIndex: UInt32(max(0, idx)))
            },
            onSelectViewScaleMode: { [weak self] mode in
                self?.viewScaleMode = mode
            },
            onCycleOverlayMode: { [weak self] in
                self?.cycleStatsOverlayMode()
            },
            onHideOverlay: { [weak self] in
                self?.hideStatsOverlay()
            },
            onClosed: { [weak self] epoch in
                self?.unregisterRemoteWindow(forEpoch: epoch)
            }
        )
        wc.updateDisplayToolbar(
            modes: remoteDisplayModes,
            scale: remoteDisplayScale,
            viewScaleMode: viewScaleMode,
            i18n: i18n,
            disabled: isApplyingScale
        )
        registerRemoteWindow(wc, forEpoch: sub.windowEpoch)
        wc.showWindow(nil)
        statusLog = "Display opened (\(sub.codec))"
    }

    func pickAndSendFile() {
        let panel = NSOpenPanel()
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = true
        if panel.runModal() == .OK {
            sendFiles(panel.urls)
        }
    }

    func sendFiles(_ urls: [URL]) {
        guard let bridge = controllerBridge else { return }
        for url in urls {
            let path = url.path
            let name = url.lastPathComponent
            DispatchQueue.global(qos: .utility).async { [weak self, weak bridge] in
                let ok = bridge?.sendFile(path: path) ?? false
                DispatchQueue.main.async {
                    guard let self else { return }
                    self.statusLog = ok
                        ? "\(self.i18n.t("file.sent")): \(name)"
                        : "\(self.i18n.t("file.send_failed")): \(name)"
                }
            }
        }
    }

    func revealDownloadsFolder() {
        let dir = FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Downloads/NNRemote", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        NSWorkspace.shared.open(dir)
    }

    func checkForUpdates() {
        updater.checkForUpdates(userInitiated: true)
    }

    func disconnectController() {
        connectGeneration += 1
        isConnecting = false
        connectError = nil
        reconnectTask?.cancel()
        reconnectTask = nil
        isReconnecting = false
        activePersistedHostId = nil
        telemetryTimer?.invalidate()
        telemetryTimer = nil
        ctrlClipboard.stop()
        audioPlayer.stop()
        for (_, wc) in openRemoteWindows {
            wc.close()
        }
        clearRemoteWindowRegistry()
        controllerBridge?.disconnect()
        controllerBridge = nil
        controllerConnected = false
        controllerNatDiag = nil
        connectionPathBadge = ""
        remoteWindows = []
        remoteDisplayScale = nil
        remoteDisplayModes = nil
        isApplyingScale = false
    }

    // MARK: - NNHostDelegate

    nonisolated func hostDidReceiveSubscribe(windowEpoch: UInt64, scopeKind: NNShareScopeKind, targetId: UInt64, codec: NNVideoCodec) {
        Task { @MainActor [weak self] in
            guard let self, let bridge = self.hostBridge else { return }
            self.refreshAuthorizedControllers()
            self.refreshActiveHostSessions()

            var resolvedTargetId = targetId
            if scopeKind == .singleWindow,
               let winInfo = self.lastHostWindowSnapshot.first(where: { $0.window_id == targetId }) {
                let rect = CGRect(
                    x: Int(winInfo.logical_rect.x),
                    y: Int(winInfo.logical_rect.y),
                    width: Int(winInfo.logical_rect.width),
                    height: Int(winInfo.logical_rect.height)
                )
                self.hostController.registerTarget(
                    windowEpoch: windowEpoch,
                    frame: rect,
                    pid: pid_t(winInfo.app_pid)
                )
            } else {
                // targetId 可以是显示索引（0, 1, 2...）或直接是 CGDirectDisplayID
                let screens = NSScreen.screens
                let idx = Int(targetId)
                let chosenScreen: NSScreen?
                if idx >= 0 && idx < screens.count {
                    chosenScreen = screens[idx]
                    if let num = chosenScreen?.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber {
                        resolvedTargetId = UInt64(num.uint32Value)
                    }
                } else {
                    chosenScreen = NSScreen.main
                }
                let screenRect = chosenScreen?.frame ?? CGRect(x: 0, y: 0, width: 1440, height: 900)
                self.hostController.registerTarget(windowEpoch: windowEpoch, frame: screenRect, pid: nil)
            }

            let onPacket: (EncodedFramePacket) -> Void = { pkt in
                bridge.pushVideoFrame(
                    windowEpoch: windowEpoch,
                    geometryEpoch: 1,
                    codecConfigGen: 1,
                    segmentId: pkt.segmentId,
                    frameSeq: pkt.frameSeq,
                    ptsUs: pkt.ptsUs,
                    codec: pkt.codec,
                    kind: pkt.kind,
                    codedWidth: pkt.codedWidth,
                    codedHeight: pkt.codedHeight,
                    visibleWidth: pkt.visibleWidth,
                    visibleHeight: pkt.visibleHeight,
                    payload: pkt.annexBData
                )
            }
            let onAudio: (UInt64, UInt32, UInt8, [Int16]) -> Void = { ptsUs, sampleRate, channels, samples in
                bridge.pushAudioPcm(ptsUs: ptsUs, sampleRate: sampleRate, channels: channels, samples: samples)
            }
            self.activeHostSubscriptions[windowEpoch] = (scopeKind, targetId, codec)
            do {
                try await self.captureManager.startCapture(
                    windowEpoch: windowEpoch,
                    scopeKind: scopeKind,
                    targetId: resolvedTargetId,
                    codec: codec,
                    fps: self.hostTargetFps,
                    hideCursorInVideo: !self.hostShowRemoteCursor,
                    captureAudio: self.audioEnabled,
                    onPacket: onPacket,
                    onAudioPcm: onAudio,
                    onStopped: { _ in }
                )
                self.statusLog = "Streaming target=\(resolvedTargetId) (\(codec), \(self.hostTargetFps)fps)"
            } catch {
                self.statusLog = "Capture start failed: \(error.localizedDescription)"
            }
        }
    }

    nonisolated func hostDidReceiveUnsubscribe(windowEpoch: UInt64) {
        Task { @MainActor [weak self] in
            self?.activeHostSubscriptions.removeValue(forKey: windowEpoch)
            self?.captureManager.stopCapture(windowEpoch: windowEpoch)
            self?.hostController.unregisterTarget(windowEpoch: windowEpoch)
        }
    }

    nonisolated func hostDidReceiveResize(windowEpoch: UInt64, logicalWidth: UInt32, logicalHeight: UInt32) {
        Task { @MainActor [weak self] in
            self?.hostController.resizeTarget(
                windowEpoch: windowEpoch,
                logicalWidth: logicalWidth,
                logicalHeight: logicalHeight
            )
        }
    }

    nonisolated func hostDidReceiveKeyFrameRequest(windowEpoch: UInt64, dueToCongestion: Bool) {
        Task { @MainActor [weak self] in
            self?.captureManager.requestKeyFrame(windowEpoch: windowEpoch)
        }
    }

    nonisolated func hostDidReceiveInput(_ event: NNInputEvent) {
        Task { @MainActor [weak self] in
            self?.hostController.injectInput(event)
        }
    }

    nonisolated func hostDidRequestReleaseKeys(_ scancodes: [UInt32]) {
        Task { @MainActor [weak self] in
            self?.hostController.releaseKeys(scancodes)
        }
    }

    nonisolated func hostDidReceiveClipboardText(_ text: String) {
        Task { @MainActor [weak self] in
            guard let self, self.clipboardSyncEnabled else { return }
            self.hostClipboard.applyRemoteText(text)
        }
    }

    nonisolated func hostDidUpdateBitrateTarget(bitrateBps: UInt32, fecRedundancyPct: UInt8) {
        Task { @MainActor [weak self] in
            guard let self else { return }
            self.captureManager.updateBitrateAll(Int(bitrateBps))
            let mbps = String(format: "%.1f", Double(bitrateBps) / 1_000_000.0)
            self.statusLog = "ABR \(mbps) Mbps · FEC \(fecRedundancyPct)%"
        }
    }

    nonisolated func hostDidReceiveFile(_ file: NNReceivedFileInfo) {
        Task { @MainActor [weak self] in
            guard let self else { return }
            self.lastReceivedFile = file
            self.statusLog = "\(self.i18n.t("file.received")): \(file.filename) (\(file.totalBytes / 1024) KB)"
        }
    }

    nonisolated func hostDidQueryDisplayModes(displayIndex: UInt32) -> NNDisplayModesInfo? {
        displayManager.getDisplayModes(displayIndex: displayIndex)
    }

    nonisolated func hostDidSetDisplayMode(
        displayIndex: UInt32,
        width: UInt32,
        height: UInt32,
        refreshHz: UInt32,
        restoreOnDisconnect: Bool
    ) -> NNDisplayModesInfo? {
        let updated = displayManager.setDisplayMode(
            displayIndex: displayIndex,
            width: width,
            height: height,
            refreshHz: refreshHz,
            restoreOnDisconnect: restoreOnDisconnect
        )
        if updated != nil {
            Task { @MainActor [weak self] in
                self?.restartActiveHostCaptures()
            }
        }
        return updated
    }

    nonisolated func hostDidUpdateStreamPreferences(_ prefs: NNStreamPreferences) {
        Task { @MainActor [weak self] in
            guard let self else { return }
            let nextFps = max(15, min(120, Int(prefs.maxFps == 0 ? 60 : prefs.maxFps)))
            let changed = (nextFps != self.hostTargetFps) || (prefs.showRemoteCursor != self.hostShowRemoteCursor)
            self.hostTargetFps = nextFps
            self.hostShowRemoteCursor = prefs.showRemoteCursor
            if changed && !self.activeHostSubscriptions.isEmpty {
                self.restartActiveHostCaptures()
            }
        }
    }

    nonisolated func hostDidDisconnectSession() {
        displayManager.restoreAllDisplays()
        Task { @MainActor [weak self] in
            self?.localDisplays = ScreenCapturer.listDisplays()
            self?.refreshActiveHostSessions()
        }
    }

    private func restartActiveHostCaptures() {
        localDisplays = ScreenCapturer.listDisplays()
        let subs = activeHostSubscriptions
        for (epoch, tuple) in subs {
            hostDidReceiveSubscribe(windowEpoch: epoch, scopeKind: tuple.0, targetId: tuple.1, codec: tuple.2)
        }
    }
}

/// 可选命令行外观覆写（默认跟随 macOS 系统浅色/深色外观；仅用于自动化截图验收）。
private enum AppearanceOverride {
    static var raw: String? {
        UserDefaults.standard.string(forKey: "dev.nnremote.appearance")?.lowercased()
    }

    static var nsAppearance: NSAppearance? {
        switch raw {
        case "light": return NSAppearance(named: .aqua)
        case "dark": return NSAppearance(named: .darkAqua)
        default: return nil
        }
    }

    static var colorScheme: ColorScheme? {
        switch raw {
        case "light": return .light
        case "dark": return .dark
        default: return nil
        }
    }
}

/// 原生 AppKit `NSVisualEffectView` 毛玻璃材质封装，真正透出桌面壁纸并随系统明暗自动适配。
private struct VisualEffectBlur: NSViewRepresentable {
    var material: NSVisualEffectView.Material
    var blendingMode: NSVisualEffectView.BlendingMode = .behindWindow
    var state: NSVisualEffectView.State = .active

    func makeNSView(context: Context) -> NSVisualEffectView {
        let view = NSVisualEffectView()
        view.material = material
        view.blendingMode = blendingMode
        view.state = state
        view.isEmphasized = false
        return view
    }

    func updateNSView(_ nsView: NSVisualEffectView, context: Context) {
        nsView.material = material
        nsView.blendingMode = blendingMode
        nsView.state = state
    }
}

/// 纯矢量 H2 双窗穿框 N 品牌徽标（无外投影，按 macOS App 图标超椭圆规范呈现）。
struct BrandLogoView: View {
    var size: CGFloat = 20

    private static let cyan = Color(red: 0.220, green: 0.741, blue: 0.973)
    private static let mint = Color(red: 0.063, green: 0.725, blue: 0.506)

    var body: some View {
        let squircle = RoundedRectangle(cornerRadius: size * 0.225, style: .continuous)
        Canvas { ctx, canvasSize in
            let s = min(canvasSize.width, canvasSize.height) / 512.0
            ctx.scaleBy(x: s, y: s)

            let bgPath = Path(CGRect(x: 0, y: 0, width: 512, height: 512))
            ctx.fill(
                bgPath,
                with: .linearGradient(
                    Gradient(colors: [
                        Color(red: 0.045, green: 0.095, blue: 0.235),
                        Color(red: 0.095, green: 0.205, blue: 0.460)
                    ]),
                    startPoint: .zero,
                    endPoint: CGPoint(x: 512, y: 512)
                )
            )

            // 后窗
            let backRect = Path(roundedRect: CGRect(x: 208, y: 104, width: 198, height: 220), cornerRadius: 36)
            ctx.fill(backRect, with: .color(Self.cyan.opacity(0.14)))
            ctx.stroke(
                backRect,
                with: .linearGradient(
                    Gradient(colors: [Self.cyan, Self.mint]),
                    startPoint: CGPoint(x: 208, y: 104),
                    endPoint: CGPoint(x: 406, y: 324)
                ),
                lineWidth: 26
            )

            // 前窗
            let frontRect = Path(roundedRect: CGRect(x: 106, y: 188, width: 198, height: 220), cornerRadius: 36)
            ctx.fill(frontRect, with: .color(Color(red: 0.055, green: 0.125, blue: 0.314)))
            ctx.stroke(frontRect, with: .color(.white.opacity(0.96)), lineWidth: 26)

            // 跨窗光带 N
            var conduit = Path()
            conduit.move(to: CGPoint(x: 172, y: 346))
            conduit.addLine(to: CGPoint(x: 172, y: 236))
            conduit.addQuadCurve(to: CGPoint(x: 192, y: 224), control: CGPoint(x: 172, y: 214))
            conduit.addLine(to: CGPoint(x: 320, y: 288))
            conduit.addQuadCurve(to: CGPoint(x: 340, y: 276), control: CGPoint(x: 340, y: 298))
            conduit.addLine(to: CGPoint(x: 340, y: 166))
            ctx.stroke(
                conduit,
                with: .linearGradient(
                    Gradient(colors: [.white, Color(red: 0.490, green: 0.827, blue: 0.988), Self.mint]),
                    startPoint: CGPoint(x: 172, y: 220),
                    endPoint: CGPoint(x: 340, y: 290)
                ),
                style: StrokeStyle(lineWidth: 28, lineCap: .round, lineJoin: .round)
            )
        }
        .frame(width: size, height: size)
        .clipShape(squircle)
        .overlay(squircle.strokeBorder(Color.white.opacity(0.16), lineWidth: 0.5))
    }
}

/// 将 macOS 窗口配置为真正的原生统一工具栏毛玻璃窗体（交还系统居中对齐三色灯，并消除首次启动乱抢光标）。
private struct WindowChromeConfigurator: NSViewRepresentable {
    var clearInitialFocus: Bool = true
    var useUnifiedToolbar: Bool = true

    final class Coordinator {
        var didClearFocus = false
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeNSView(context: Context) -> NSView {
        let v = NSView()
        DispatchQueue.main.async { apply(v.window, coordinator: context.coordinator) }
        return v
    }

    func updateNSView(_ nsView: NSView, context: Context) {
        DispatchQueue.main.async { apply(nsView.window, coordinator: context.coordinator) }
    }

    private func apply(_ window: NSWindow?, coordinator: Coordinator) {
        guard let w = window else { return }
        w.appearance = AppearanceOverride.nsAppearance
        w.isOpaque = false
        w.backgroundColor = .clear
        w.titlebarAppearsTransparent = true
        w.titleVisibility = .hidden
        w.styleMask.insert(.fullSizeContentView)
        if useUnifiedToolbar {
            w.toolbarStyle = .unified
        }
        w.isMovableByWindowBackground = true
        if clearInitialFocus && !coordinator.didClearFocus {
            coordinator.didClearFocus = true
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.05) {
                if w.firstResponder is NSTextView {
                    w.makeFirstResponder(nil)
                }
            }
        }
    }
}

// MARK: - Apple Frosted Glass Surface Primitives (Single-Layer Material, Zero Blur-on-Blur)

/// macOS 质感浮起卡片：摒弃材质套材质（避免深色泥灰），在系统 `.underWindowBackground` 之上以纯粹半透白/炭黑建立清晰三级阶梯。
private struct AppleGlassCard<Content: View>: View {
    @Environment(\.colorScheme) private var colorScheme
    var highlighted: Bool = false
    @ViewBuilder var content: () -> Content

    private var shape: RoundedRectangle {
        RoundedRectangle(cornerRadius: 16, style: .continuous)
    }

    var body: some View {
        content()
            .padding(20)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            .background {
                shape.fill(
                    colorScheme == .dark
                        ? Color.white.opacity(highlighted ? 0.085 : 0.060)
                        : Color.white.opacity(highlighted ? 0.88 : 0.78)
                )
            }
            .overlay {
                // 纯垂直顶光 0.5pt 物理细边
                shape.strokeBorder(
                    LinearGradient(
                        colors: colorScheme == .dark
                            ? [Color.white.opacity(0.18), Color.white.opacity(0.05)]
                            : [Color.white.opacity(0.95), Color.black.opacity(0.09)],
                        startPoint: .top,
                        endPoint: .bottom
                    ),
                    lineWidth: 0.5
                )
            }
            .shadow(
                color: colorScheme == .dark ? Color.black.opacity(0.18) : Color.black.opacity(0.055),
                radius: colorScheme == .dark ? 8 : 10,
                x: 0,
                y: 3
            )
    }
}

/// 克制的 Apple 系统蓝实心按钮（无渐变、无外发光）。
private struct ApplePrimaryButtonStyle: ButtonStyle {
    var disabled: Bool = false

    func makeBody(configuration: Configuration) -> some View {
        let shape = RoundedRectangle(cornerRadius: 10, style: .continuous)
        configuration.label
            .foregroundStyle(disabled ? AnyShapeStyle(.tertiary) : AnyShapeStyle(Color.white))
            .background {
                if disabled {
                    shape.fill(Color.primary.opacity(0.08))
                } else {
                    shape.fill(Color.accentColor.opacity(configuration.isPressed ? 0.84 : 1.0))
                }
            }
            .overlay {
                if !disabled {
                    shape.strokeBorder(Color.white.opacity(0.20), lineWidth: 0.5)
                }
            }
            .scaleEffect(configuration.isPressed ? 0.985 : 1.0)
            .animation(.easeOut(duration: 0.12), value: configuration.isPressed)
    }
}

/// 轻盈的 Apple 次级按钮（浅色洁净白底 / 深色微亮浮层 + 0.5pt 分隔边）。
private struct AppleGlassButtonStyle: ButtonStyle {
    @Environment(\.colorScheme) private var colorScheme
    var cornerRadius: CGFloat = 10

    func makeBody(configuration: Configuration) -> some View {
        let shape = RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
        configuration.label
            .foregroundStyle(.primary)
            .background {
                shape.fill(
                    colorScheme == .dark
                        ? Color.white.opacity(configuration.isPressed ? 0.16 : 0.10)
                        : Color.white.opacity(configuration.isPressed ? 0.95 : 0.82)
                )
            }
            .overlay {
                shape.strokeBorder(
                    colorScheme == .dark ? Color.white.opacity(0.14) : Color.black.opacity(0.11),
                    lineWidth: 0.5
                )
            }
            .scaleEffect(configuration.isPressed ? 0.985 : 1.0)
            .animation(.easeOut(duration: 0.12), value: configuration.isPressed)
    }
}

/// 苹果风极简毛玻璃主界面：原生 Unified Toolbar 精确对齐红黄绿灯 + 单层系统毛玻璃清晰明度阶梯。
struct ContentView: View {
    @ObservedObject var model: AppModel
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.openWindow) private var openWindow
    @FocusState private var isTicketFieldFocused: Bool
    private var i18n: NNI18n { model.i18n }

    private var needsPermission: Bool {
        !model.permissions.screenRecordingGranted || !model.permissions.accessibilityGranted
    }

    private var hairlineColor: Color {
        colorScheme == .dark ? Color.white.opacity(0.10) : Color.black.opacity(0.08)
    }

    private var insetFill: Color {
        colorScheme == .dark ? Color.black.opacity(0.24) : Color.black.opacity(0.042)
    }

    var body: some View {
        ZStack {
            // Layer 0: 原生系统级窗口毛玻璃（深色为深邃炭黑，浅色为清透乳白，彻底告别水泥灰雾）
            VisualEffectBlur(material: .underWindowBackground, blendingMode: .behindWindow, state: .active)
                .ignoresSafeArea()

            VStack(spacing: 0) {
                Rectangle()
                    .fill(hairlineColor)
                    .frame(height: 0.5)

                VStack(alignment: .leading, spacing: 14) {
                    if needsPermission {
                        permissionBanner
                    }

                    // Layer 1: 左右等宽双浮起卡片
                    HStack(alignment: .top, spacing: 16) {
                        shareThisMacCard
                        connectRemoteCard
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
                .padding(.horizontal, 20)
                .padding(.top, 16)
                .padding(.bottom, 20)
            }
        }
        .frame(minWidth: 820, minHeight: 520)
        .background(WindowChromeConfigurator(clearInitialFocus: true, useUnifiedToolbar: true))
        .preferredColorScheme(AppearanceOverride.colorScheme)
        .toolbar {
            ToolbarItem(placement: .navigation) {
                HStack(spacing: 8) {
                    BrandLogoView(size: 20)
                    Text("NNRemote")
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(.primary)
                }
                .padding(.leading, 4)
            }

            ToolbarItem(placement: .automatic) {
                Spacer()
            }

            ToolbarItemGroup(placement: .primaryAction) {
                if model.lastReceivedFile != nil {
                    Button {
                        model.revealDownloadsFolder()
                    } label: {
                        Label(i18n.t("file.open_downloads"), systemImage: "folder")
                    }
                }

                if model.updater.hasActionableUpdate {
                    Button {
                        model.updater.showUpdateSheet = true
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: "arrow.down.circle.fill")
                            Text(toolbarUpdateBadgeText)
                                .font(.system(size: 11.5, weight: .semibold))
                        }
                        .foregroundStyle(Color.accentColor)
                    }
                }

                Button {
                    model.openSettings(tab: model.settingsTab)
                } label: {
                    HStack(spacing: 5) {
                        Image(systemName: "gearshape")
                            .font(.system(size: 12, weight: .medium))
                        Text(i18n.t("header.settings"))
                            .font(.system(size: 12.5, weight: .medium))
                    }
                    .padding(.horizontal, 6)
                }
                .accessibilityLabel(i18n.t("header.settings"))
            }
        }
        .onChange(of: model.settingsOpenNonce) { _, _ in
            openWindow(id: "settings")
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            model.refreshClipboardCandidate()
        }
        .onAppear {
            model.refreshClipboardCandidate()
        }
        .sheet(isPresented: $model.showZoomedQR) {
            ZoomedQRSheet(model: model)
        }
        .sheet(isPresented: Binding(
            get: { model.updater.showUpdateSheet },
            set: { model.updater.showUpdateSheet = $0 }
        )) {
            UpdateSheetView(updater: model.updater, i18n: i18n)
        }
    }

    private var toolbarUpdateBadgeText: String {
        switch model.updater.phase {
        case .available(let info):
            return "v\(info.latest_version)"
        case .downloading(_, let p, _, _):
            return "\(Int(p * 100))%"
        case .verifying:
            return "SHA…"
        case .readyToInstall:
            return i18n.t("update.install_now")
        default:
            return i18n.t("update.available")
        }
    }

    // MARK: - Conditional Permission Banner (Only when missing)

    private var permissionBanner: some View {
        HStack(spacing: 10) {
            Image(systemName: "exclamationmark.shield.fill")
                .font(.system(size: 14))
                .foregroundStyle(.orange)
            Text(i18n.t("perm.banner"))
                .font(.system(size: 12))
                .foregroundStyle(.primary)
            Spacer()
            if !model.permissions.screenRecordingGranted {
                Button(i18n.t("perm.screen.req")) { MacPermissionStatus.requestScreenRecording() }
                    .controlSize(.small)
                    .buttonStyle(.bordered)
            }
            if !model.permissions.accessibilityGranted {
                Button(i18n.t("perm.acc.req")) { MacPermissionStatus.requestAccessibilityPrompt() }
                    .controlSize(.small)
                    .buttonStyle(.bordered)
            }
            Button(i18n.t("btn.refresh")) { model.refreshPermissions() }
                .font(.system(size: 11.5, weight: .medium))
                .buttonStyle(.plain)
                .foregroundStyle(Color.accentColor)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 9)
        .background(
            colorScheme == .dark ? Color.orange.opacity(0.14) : Color.orange.opacity(0.10),
            in: RoundedRectangle(cornerRadius: 11, style: .continuous)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 11, style: .continuous)
                .strokeBorder(Color.orange.opacity(0.32), lineWidth: 0.5)
        )
    }

    // MARK: - Left Card: Share This Mac

    private var shareThisMacCard: some View {
        AppleGlassCard(highlighted: model.hostRunning) {
            VStack(alignment: .leading, spacing: 14) {
                HStack(spacing: 8) {
                    Image(systemName: "display")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(model.hostRunning ? Color.accentColor : .secondary)
                    Text(i18n.t("card.share.title"))
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(.primary)
                    Spacer()

                    if model.hostRunning {
                        HStack(spacing: 5) {
                            Circle()
                                .fill(Color.green)
                                .frame(width: 6.5, height: 6.5)
                            Text(i18n.t("card.share.running"))
                                .font(.system(size: 11.5, weight: .medium))
                                .foregroundStyle(.secondary)
                        }
                        .padding(.trailing, 4)

                        Button {
                            model.stopHost()
                        } label: {
                            Text(i18n.t("card.share.stop"))
                                .font(.system(size: 11.5, weight: .medium))
                                .padding(.horizontal, 10)
                                .padding(.vertical, 4)
                        }
                        .buttonStyle(AppleGlassButtonStyle(cornerRadius: 7))
                    } else {
                        Text(i18n.t("card.share.off"))
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundStyle(.secondary)
                            .padding(.horizontal, 9)
                            .padding(.vertical, 3)
                            .background(insetFill, in: Capsule())
                    }
                }

                Rectangle()
                    .fill(hairlineColor)
                    .frame(height: 0.5)

                if model.hostRunning {
                    hostRunningBody
                } else {
                    hostIdleBody
                }
            }
        }
    }

    private var hostIdleBody: some View {
        VStack(spacing: 16) {
            Spacer(minLength: 6)

            ZStack {
                RoundedRectangle(cornerRadius: 18, style: .continuous)
                    .fill(colorScheme == .dark ? Color.white.opacity(0.07) : Color.white.opacity(0.92))
                    .frame(width: 64, height: 64)
                    .overlay(
                        RoundedRectangle(cornerRadius: 18, style: .continuous)
                            .strokeBorder(hairlineColor, lineWidth: 0.5)
                    )
                    .shadow(color: Color.black.opacity(colorScheme == .dark ? 0.16 : 0.05), radius: 6, y: 2)

                Image(systemName: "macbook")
                    .font(.system(size: 27, weight: .light))
                    .foregroundStyle(.primary.opacity(0.84))
            }

            VStack(spacing: 6) {
                Text(i18n.t("card.share.idle_title"))
                    .font(.system(size: 15.5, weight: .semibold))
                    .foregroundStyle(.primary)
                Text(i18n.t("card.share.idle_desc"))
                    .font(.system(size: 12.5))
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .lineSpacing(2)
                    .frame(maxWidth: 276)
            }

            Button {
                model.startHost()
            } label: {
                Text(i18n.t("card.share.start"))
                    .font(.system(size: 13.5, weight: .semibold))
                    .padding(.horizontal, 26)
                    .padding(.vertical, 9.5)
            }
            .buttonStyle(ApplePrimaryButtonStyle())
            .padding(.top, 2)

            Spacer(minLength: 10)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var hostRunningBody: some View {
        VStack(spacing: 12) {
            if !model.activeHostSessions.isEmpty {
                activeHostSessionsCard
            }

            if model.isTicketExpired {
                VStack(spacing: 12) {
                    Spacer(minLength: 10)
                    Image(systemName: "clock.badge.exclamationmark")
                        .font(.system(size: 32, weight: .light))
                        .foregroundStyle(.secondary)
                    Text(i18n.t("card.share.expired_title"))
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(.primary)
                    Button {
                        model.reissueTicket()
                    } label: {
                        Text(i18n.t("card.share.expired_btn"))
                            .font(.system(size: 13, weight: .semibold))
                            .padding(.horizontal, 20)
                            .padding(.vertical, 8)
                    }
                    .buttonStyle(ApplePrimaryButtonStyle())
                    Spacer(minLength: 10)
                }
                .frame(maxWidth: .infinity, minHeight: 196)
            } else {
                // 整数倍锐利像素渲染二维码 + 12pt 纯白静区（无重影黑晕）
                let qrDim: CGFloat = model.activeHostSessions.isEmpty ? 148 : 114
                if let qr = QRCodeRenderer.render(model.currentTicket, scale: 8) {
                    Button {
                        model.showZoomedQR = true
                    } label: {
                        VStack(spacing: 6) {
                            Image(nsImage: qr)
                                .interpolation(.none)
                                .resizable()
                                .scaledToFit()
                                .frame(width: qrDim, height: qrDim)
                                .padding(model.activeHostSessions.isEmpty ? 12 : 9)
                                .background(Color.white, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                                .overlay(
                                    RoundedRectangle(cornerRadius: 14, style: .continuous)
                                        .strokeBorder(Color.black.opacity(0.07), lineWidth: 0.5)
                                )
                                .shadow(
                                    color: Color.black.opacity(colorScheme == .dark ? 0.14 : 0.06),
                                    radius: 6,
                                    y: 2
                                )

                            Text(i18n.t("card.share.qr_zoom"))
                                .font(.system(size: 11))
                                .foregroundStyle(.secondary)
                        }
                    }
                    .buttonStyle(.plain)
                }

                // 凭证铭牌行：内联权限切换（可控制/仅查看）· 实时倒计时 · 截断连接码摘要
                HStack(spacing: 6) {
                    Menu {
                        Button {
                            model.setShareReadOnly(false)
                        } label: {
                            Label(i18n.t("card.share.perm_control"), systemImage: model.ticketIssuedReadOnly ? "" : "checkmark")
                        }
                        Button {
                            model.setShareReadOnly(true)
                        } label: {
                            Label(i18n.t("card.share.perm_view"), systemImage: model.ticketIssuedReadOnly ? "checkmark" : "")
                        }
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: model.ticketIssuedReadOnly ? "eye" : "cursorarrow.click.2")
                                .font(.system(size: 10.5))
                            Text(model.ticketIssuedReadOnly ? i18n.t("card.share.perm_view") : i18n.t("card.share.perm_control"))
                                .font(.system(size: 11.5, weight: .medium))
                        }
                        .foregroundStyle(.primary.opacity(0.88))
                    }
                    .menuStyle(.borderlessButton)
                    .fixedSize()

                    Text("·")
                        .foregroundStyle(.tertiary)

                    Text("\(i18n.t("card.share.remaining")) \(model.formattedCountdown)")
                        .font(.system(size: 11.5, weight: .medium))
                        .monospacedDigit()
                        .foregroundStyle(model.ticketRemainingSecs <= 30 ? .orange : .secondary)

                    Spacer(minLength: 4)

                    Text(model.maskedTicketPreview)
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                .padding(.horizontal, 11)
                .padding(.vertical, 6.5)
                .background(insetFill, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 9, style: .continuous)
                        .strokeBorder(hairlineColor, lineWidth: 0.5)
                )
            }

            // 复制连接码（SF Symbol 原生 replace 动效）+ 换新码（即时作废旧码）
            HStack(spacing: 8) {
                Button {
                    model.copyTicket()
                } label: {
                    HStack(spacing: 6) {
                        Image(systemName: model.justCopiedTicket ? "checkmark" : "doc.on.doc")
                            .font(.system(size: 12, weight: .semibold))
                            .contentTransition(.symbolEffect(.replace))
                        Text(model.justCopiedTicket ? i18n.t("card.share.copied") : i18n.t("card.share.copy"))
                            .font(.system(size: 13, weight: .semibold))
                    }
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 8.5)
                }
                .buttonStyle(ApplePrimaryButtonStyle(disabled: model.isTicketExpired))
                .disabled(model.isTicketExpired)

                Button {
                    model.reissueTicket()
                } label: {
                    HStack(spacing: 5) {
                        Image(systemName: "arrow.clockwise")
                            .font(.system(size: 11.5, weight: .medium))
                        Text(i18n.t("card.share.new_code"))
                            .font(.system(size: 12.5, weight: .medium))
                    }
                    .padding(.horizontal, 13)
                    .padding(.vertical, 8.5)
                }
                .buttonStyle(AppleGlassButtonStyle())
            }

            // 先讲人话结果的紧凑网络状态入口（点击直达本机共享 NAT 诊断）
            if let diag = model.hostNatDiag {
                let isWarn = diag.diag_code == "CAPTIVE_PORTAL" || diag.diag_code == "UDP_BLOCKED_RELAY"
                let isProbing = diag.diag_code == "PROBING"
                let isRelay = diag.diag_code.contains("RELAY")
                Button {
                    model.openSettings(tab: .network, source: .host)
                } label: {
                    HStack(spacing: 7) {
                        Circle()
                            .fill(isWarn ? Color.orange : (isProbing ? Color.secondary.opacity(0.6) : (isRelay ? Color.accentColor : Color.green)))
                            .frame(width: 6.5, height: 6.5)
                        Text(i18n.natDiagText(diag.diag_code))
                            .font(.system(size: 11.5))
                            .foregroundStyle(.primary.opacity(0.88))
                            .lineLimit(1)
                            .truncationMode(.tail)
                        Spacer(minLength: 6)
                        HStack(spacing: 3) {
                            Text(i18n.t("net.details"))
                                .font(.system(size: 11.5, weight: .medium))
                            Image(systemName: "chevron.right")
                                .font(.system(size: 9.5, weight: .semibold))
                        }
                        .foregroundStyle(.secondary)
                    }
                    .padding(.horizontal, 11)
                    .padding(.vertical, 7.5)
                    .background(insetFill, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 9, style: .continuous)
                            .strokeBorder(hairlineColor, lineWidth: 0.5)
                    )
                }
                .buttonStyle(.plain)
            }

            Spacer(minLength: 0)

            // 底部可访问本机的设备入口
            let activeCount = model.authorizedControllers.filter { !$0.revoked }.count
            Button {
                model.openSettings(tab: .security)
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "lock.shield")
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                    Text("\(i18n.t("card.share.devices_btn")) (\(activeCount))")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(.secondary)
                    Spacer()
                    Image(systemName: "chevron.right")
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(.tertiary)
                }
                .padding(.top, 2)
            }
            .buttonStyle(.plain)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    /// 被控端实时连入状态面板：一眼看到谁正在控制/查看本机、传输模式/RTT/实时推流速度，并支持一键断开。
    private var activeHostSessionsCard: some View {
        VStack(alignment: .leading, spacing: 7) {
            HStack(spacing: 6) {
                Circle()
                    .fill(Color.green)
                    .frame(width: 7, height: 7)
                Text("\(i18n.t("host.active.sessions_count")) (\(model.activeHostSessions.count))")
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(.primary)
                Spacer()
            }
            ForEach(model.activeHostSessions) { sess in
                let elapsed = max(0, Int(Date().timeIntervalSince1970) - Int(sess.connected_at_unix_s))
                HStack(spacing: 8) {
                    VStack(alignment: .leading, spacing: 2) {
                        HStack(spacing: 5) {
                            Text(sess.client_label.isEmpty ? String(sess.peer_id.prefix(10)) : sess.client_label)
                                .font(.system(size: 12.5, weight: .semibold))
                                .foregroundStyle(.primary)
                                .lineLimit(1)
                            Text(sess.read_only ? i18n.t("card.share.perm_view") : i18n.t("card.share.perm_control"))
                                .font(.system(size: 10, weight: .medium))
                                .foregroundStyle(sess.read_only ? Color.blue : Color.green)
                                .padding(.horizontal, 5.5)
                                .padding(.vertical, 1.5)
                                .background((sess.read_only ? Color.blue : Color.green).opacity(0.14), in: Capsule())
                        }
                        Text("\(sess.is_relay ? "Relay" : "P2P") \(String(format: "%.1fms", sess.rtt_ms)) · ↑ \(formatBitrateBps(sess.tx_bps)) · \(formatDurationSecs(elapsed))")
                            .font(.system(size: 10.5, design: .monospaced))
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                    Spacer(minLength: 4)
                    Button {
                        model.disconnectHostSession(sess.session_id)
                    } label: {
                        Text(i18n.t("host.active.disconnect"))
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(.red)
                            .padding(.horizontal, 9)
                            .padding(.vertical, 4)
                            .background(Color.red.opacity(0.12), in: Capsule())
                    }
                    .buttonStyle(.plain)
                }
            }
        }
        .padding(.horizontal, 11)
        .padding(.vertical, 9)
        .background(
            Color.green.opacity(colorScheme == .dark ? 0.12 : 0.08),
            in: RoundedRectangle(cornerRadius: 11, style: .continuous)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 11, style: .continuous)
                .strokeBorder(Color.green.opacity(0.28), lineWidth: 0.6)
        )
    }

    // MARK: - Right Card: Connect to Remote Computer

    private var connectRemoteCard: some View {
        AppleGlassCard(highlighted: model.controllerConnected) {
            VStack(alignment: .leading, spacing: 14) {
                HStack(spacing: 8) {
                    Image(systemName: "macbook.and.iphone")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(model.controllerConnected ? Color.accentColor : .secondary)
                    Text(i18n.t("card.connect.title"))
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(.primary)
                    Spacer()
                    if model.controllerConnected || model.isReconnecting {
                        Button {
                            model.disconnectController()
                        } label: {
                            Text(i18n.t("ctrl.disconnect"))
                                .font(.system(size: 11.5, weight: .medium))
                                .foregroundStyle(.red)
                                .padding(.horizontal, 10)
                                .padding(.vertical, 4)
                                .background(Color.red.opacity(0.10), in: Capsule())
                        }
                        .buttonStyle(.plain)
                    }
                }

                Rectangle()
                    .fill(hairlineColor)
                    .frame(height: 0.5)

                if model.controllerConnected {
                    connectedRemoteSection
                } else {
                    disconnectedRemoteSection
                }
            }
        }
    }

    private var disconnectedRemoteSection: some View {
        VStack(alignment: .leading, spacing: 12) {
            // 连接码输入框（内置一键粘贴 + 标准 Apple 2pt 聚焦环）+ 异步连接按钮
            HStack(spacing: 8) {
                HStack(spacing: 6) {
                    TextField(
                        "",
                        text: $model.ticketInput,
                        prompt: Text(i18n.t("card.connect.ph")).foregroundStyle(.secondary)
                    )
                    .font(.system(size: 12.5, design: .monospaced))
                    .textFieldStyle(.plain)
                    .focused($isTicketFieldFocused)
                    .onSubmit {
                        if !model.ticketInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !model.isConnecting {
                            model.connectWithTicket()
                        }
                    }

                    if model.ticketInput.isEmpty {
                        Button {
                            model.pasteTicketFromClipboard()
                        } label: {
                            Text(i18n.t("card.connect.paste"))
                                .font(.system(size: 11, weight: .medium))
                                .foregroundStyle(.secondary)
                                .padding(.horizontal, 7)
                                .padding(.vertical, 3)
                                .background(insetFill, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                        }
                        .buttonStyle(.plain)
                    } else {
                        Button {
                            model.ticketInput = ""
                        } label: {
                            Image(systemName: "xmark.circle.fill")
                                .font(.system(size: 12))
                                .foregroundStyle(.secondary)
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(.horizontal, 11)
                .padding(.vertical, 8)
                .background(
                    colorScheme == .dark ? Color.black.opacity(0.28) : Color.white.opacity(0.92),
                    in: RoundedRectangle(cornerRadius: 10, style: .continuous)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .strokeBorder(
                            isTicketFieldFocused
                                ? Color.accentColor.opacity(0.55)
                                : (colorScheme == .dark ? Color.white.opacity(0.14) : Color.black.opacity(0.14)),
                            lineWidth: isTicketFieldFocused ? 1.75 : 0.6
                        )
                )

                let canConnect = !model.ticketInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !model.isConnecting
                Button {
                    model.connectWithTicket()
                } label: {
                    HStack(spacing: 5) {
                        if model.isConnecting {
                            ProgressView()
                                .controlSize(.small)
                        }
                        Text(i18n.t("card.connect.go"))
                            .font(.system(size: 13, weight: .semibold))
                    }
                    .padding(.horizontal, 16)
                    .padding(.vertical, 8.5)
                }
                .buttonStyle(ApplePrimaryButtonStyle(disabled: !canConnect))
                .disabled(!canConnect)
            }

            // 剪贴板 nnr1: 智能感知胶囊（仅窗口激活且剪贴板为他人连接码时出现，零轮询）
            if let clip = model.clipboardTicketCandidate, !model.isConnecting {
                let preview = clip.count > 18 ? "\(clip.prefix(10))…\(clip.suffix(4))" : clip
                HStack(spacing: 8) {
                    Image(systemName: "doc.on.clipboard")
                        .font(.system(size: 11.5))
                        .foregroundStyle(Color.accentColor)
                    Text("\(i18n.t("card.connect.clip_detected")) (\(preview))")
                        .font(.system(size: 11.5))
                        .foregroundStyle(.primary.opacity(0.88))
                        .lineLimit(1)
                    Spacer()
                    Button {
                        model.connectFromClipboardCandidate()
                    } label: {
                        Text(i18n.t("card.connect.clip_action"))
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(Color.accentColor)
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, 11)
                .padding(.vertical, 7.5)
                .background(Color.accentColor.opacity(colorScheme == .dark ? 0.14 : 0.08), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 9, style: .continuous)
                        .strokeBorder(Color.accentColor.opacity(0.24), lineWidth: 0.5)
                )
            }

            // 异步连接中 / 就地失败重试提示（彻底修复静默无反馈 Bug）
            if model.isConnecting {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text(i18n.t("card.connect.connecting"))
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                    Spacer()
                }
                .padding(.horizontal, 11)
                .padding(.vertical, 8)
                .background(insetFill, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
            } else if let err = model.connectError {
                HStack(spacing: 8) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 12))
                        .foregroundStyle(.orange)
                    Text(err)
                        .font(.system(size: 12))
                        .foregroundStyle(.primary.opacity(0.9))
                        .lineLimit(2)
                    Spacer()
                    Button {
                        model.connectWithTicket()
                    } label: {
                        Text(i18n.t("card.connect.retry"))
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(Color.accentColor)
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, 11)
                .padding(.vertical, 8)
                .background(Color.orange.opacity(colorScheme == .dark ? 0.14 : 0.10), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 9, style: .continuous)
                        .strokeBorder(Color.orange.opacity(0.28), lineWidth: 0.5)
                )
            } else if model.isReconnecting {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text(model.statusLog)
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                }
                .padding(.horizontal, 11)
                .padding(.vertical, 7.5)
                .background(insetFill, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
            }

            // 无已连接电脑时：不悬空显示列表标题，直接紧贴输入框下方给出温和清晰的引导
            if model.knownHosts.isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    Text(i18n.t("card.connect.empty_title"))
                        .font(.system(size: 12.5, weight: .medium))
                        .foregroundStyle(.primary.opacity(0.84))
                    Text(i18n.t("card.connect.empty_desc"))
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                        .lineSpacing(2)
                }
                .padding(.top, 6)
                Spacer(minLength: 0)
            } else {
                Text(i18n.t("ctrl.saved_hosts"))
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(.secondary)
                    .padding(.top, 4)

                ScrollView {
                    VStack(spacing: 0) {
                        ForEach(Array(model.knownHosts.enumerated()), id: \.element.id) { idx, host in
                            HStack(spacing: 10) {
                                ZStack {
                                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                                        .fill(Color.accentColor.opacity(0.12))
                                        .frame(width: 30, height: 30)
                                    Image(systemName: "desktopcomputer")
                                        .font(.system(size: 14, weight: .medium))
                                        .foregroundStyle(Color.accentColor)
                                }
                                VStack(alignment: .leading, spacing: 1.5) {
                                    Text(host.label)
                                        .font(.system(size: 13, weight: .medium))
                                        .foregroundStyle(.primary)
                                        .lineLimit(1)
                                    Text(String(host.host_id.prefix(16)) + "…")
                                        .font(.system(size: 11, design: .monospaced))
                                        .foregroundStyle(.secondary)
                                }
                                Spacer()
                                Button {
                                    model.connectPersistedHost(host)
                                } label: {
                                    Text(i18n.t("ctrl.reconnect"))
                                        .font(.system(size: 12, weight: .medium))
                                        .padding(.horizontal, 11)
                                        .padding(.vertical, 5)
                                }
                                .buttonStyle(AppleGlassButtonStyle(cornerRadius: 8))
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 9)

                            if idx < model.knownHosts.count - 1 {
                                Rectangle()
                                    .fill(hairlineColor)
                                    .frame(height: 0.5)
                                    .padding(.leading, 52)
                            }
                        }
                    }
                    .background(insetFill, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                            .strokeBorder(hairlineColor, lineWidth: 0.5)
                    )
                }
            }
        }
    }

    private var connectedRemoteSection: some View {
        VStack(alignment: .leading, spacing: 10) {
            if !model.connectionPathBadge.isEmpty {
                let isRelay = model.controllerNatDiag?.active_path_kind == "relay"
                Button {
                    model.openSettings(tab: .network, source: .controller)
                } label: {
                    HStack(spacing: 7) {
                        Circle()
                            .fill(isRelay ? Color.accentColor : Color.green)
                            .frame(width: 6.5, height: 6.5)
                        Text(model.connectionPathBadge)
                            .font(.system(size: 11.5, design: .monospaced))
                            .foregroundStyle(.primary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                        Spacer()
                        Image(systemName: "chevron.right")
                            .font(.system(size: 9.5, weight: .semibold))
                            .foregroundStyle(.secondary)
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6.5)
                    .background(insetFill, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 8, style: .continuous)
                            .strokeBorder(hairlineColor, lineWidth: 0.5)
                    )
                }
                .buttonStyle(.plain)
            }

            if let cDiag = model.controllerNatDiag, cDiag.active_path_kind == "relay" {
                HStack(spacing: 6) {
                    Image(systemName: "info.circle.fill").foregroundStyle(Color.accentColor)
                    Text(i18n.natDiagText(cDiag.diag_code))
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                        .lineLimit(2)
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 6)
                .background(insetFill, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            }

            // 快捷操作栏
            HStack(spacing: 8) {
                Button {
                    model.openFullDisplay()
                } label: {
                    HStack(spacing: 6) {
                        Image(systemName: "rectangle.inset.filled")
                            .font(.system(size: 12))
                        Text(i18n.t("ctrl.open_display"))
                            .font(.system(size: 12.5, weight: .semibold))
                    }
                    .padding(.horizontal, 13)
                    .padding(.vertical, 7.5)
                }
                .buttonStyle(ApplePrimaryButtonStyle())

                Button {
                    model.pickAndSendFile()
                } label: {
                    Label(i18n.t("ctrl.send_file"), systemImage: "paperplane")
                        .font(.system(size: 12, weight: .medium))
                        .padding(.horizontal, 11)
                        .padding(.vertical, 7.5)
                }
                .buttonStyle(AppleGlassButtonStyle(cornerRadius: 9))

                Spacer()

                Picker(i18n.t("ctrl.display_picker"), selection: $model.selectedDisplayIndex) {
                    ForEach(0..<4, id: \.self) { idx in
                        Text("\(i18n.t("ctrl.display_picker")) #\(idx + 1)").tag(idx)
                    }
                }
                .labelsHidden()
                .frame(width: 96)

                Button {
                    model.refreshRemoteWindows()
                } label: {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 12, weight: .medium))
                        .padding(7)
                }
                .buttonStyle(AppleGlassButtonStyle(cornerRadius: 8))
                .accessibilityLabel(i18n.t("btn.refresh"))
            }

            // 远端显示分辨率 & Windows 缩放倍率快捷条（按 Host 能力自动显隐）
            let hasRes = (model.remoteDisplayModes?.supported == true && !(model.remoteDisplayModes?.modes.isEmpty ?? true))
            let hasScale = (model.remoteDisplayScale?.supported == true && !(model.remoteDisplayScale?.supported_scales_pct.isEmpty ?? true))
            if hasRes || hasScale {
                HStack(spacing: 10) {
                    if let modes = model.remoteDisplayModes, hasRes {
                        HStack(spacing: 5) {
                            Image(systemName: "rectangle.on.rectangle.angled")
                                .font(.system(size: 11, weight: .medium))
                                .foregroundStyle(.secondary)
                            Menu {
                                Button {
                                    model.matchClientResolutionNow()
                                } label: {
                                    Label(i18n.t("ctrl.res_match_client"), systemImage: "macbook")
                                }
                                if modes.native_width > 0 && modes.native_height > 0 {
                                    Button {
                                        model.applyRemoteDisplayMode(width: 0, height: 0)
                                    } label: {
                                        Label("\(i18n.t("ctrl.res_restore")) (\(modes.native_width)×\(modes.native_height))", systemImage: "arrow.uturn.backward")
                                    }
                                }
                                Divider()
                                ForEach(modes.modes.prefix(16), id: \.self) { m in
                                    Button {
                                        model.applyRemoteDisplayMode(width: m.width, height: m.height, refreshHz: m.refresh_hz)
                                    } label: {
                                        let hz = m.refresh_hz > 0 ? " @\(m.refresh_hz)Hz" : ""
                                        if m.width == modes.current_width && m.height == modes.current_height {
                                            Label("\(m.width)×\(m.height)\(hz)", systemImage: "checkmark")
                                        } else {
                                            Text("\(m.width)×\(m.height)\(hz)")
                                        }
                                    }
                                }
                            } label: {
                                Text("\(modes.current_width)×\(modes.current_height)")
                                    .font(.system(size: 11.5, weight: .semibold))
                                    .monospacedDigit()
                                    .foregroundStyle(.primary)
                            }
                            .menuStyle(.borderlessButton)
                            .fixedSize()
                            .disabled(model.isApplyingScale)
                        }
                    }

                    if hasRes && hasScale {
                        Rectangle()
                            .fill(hairlineColor)
                            .frame(width: 0.5, height: 14)
                    }

                    if let scale = model.remoteDisplayScale, hasScale {
                        HStack(spacing: 5) {
                            Image(systemName: "textformat.size")
                                .font(.system(size: 11, weight: .medium))
                                .foregroundStyle(.secondary)
                            Menu {
                                ForEach(scale.supported_scales_pct, id: \.self) { pct in
                                    Button {
                                        model.applyRemoteDisplayScale(pct)
                                    } label: {
                                        let rec = pct == scale.recommended_scale_pct ? " (\(i18n.t("ctrl.scale_rec")))" : ""
                                        if pct == scale.current_scale_pct {
                                            Label("\(pct)%\(rec)", systemImage: "checkmark")
                                        } else {
                                            Text("\(pct)%\(rec)")
                                        }
                                    }
                                }
                            } label: {
                                HStack(spacing: 3) {
                                    Text("\(scale.current_scale_pct)%")
                                        .font(.system(size: 11.5, weight: .semibold))
                                        .monospacedDigit()
                                    if scale.current_scale_pct == scale.recommended_scale_pct {
                                        Text("(\(i18n.t("ctrl.scale_rec")))")
                                            .font(.system(size: 10.5))
                                            .foregroundStyle(.secondary)
                                    }
                                }
                                .foregroundStyle(.primary)
                            }
                            .menuStyle(.borderlessButton)
                            .fixedSize()
                            .disabled(model.isApplyingScale)
                        }
                    }

                    Spacer(minLength: 4)
                    if model.isApplyingScale {
                        ProgressView().controlSize(.mini)
                    }
                }
                .padding(.horizontal, 11)
                .padding(.vertical, 6.5)
                .background(insetFill, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 9, style: .continuous)
                        .strokeBorder(hairlineColor, lineWidth: 0.5)
                )
            }

            if model.remoteWindows.isEmpty {
                VStack(spacing: 6) {
                    Spacer()
                    Text(i18n.t("card.connect.windows_empty"))
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                    Spacer()
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ScrollView {
                    VStack(spacing: 0) {
                        ForEach(Array(model.remoteWindows.enumerated()), id: \.element.id) { idx, win in
                            HStack(spacing: 10) {
                                VStack(alignment: .leading, spacing: 1.5) {
                                    Text(win.title)
                                        .font(.system(size: 12.5, weight: .medium))
                                        .foregroundStyle(.primary)
                                        .lineLimit(1)
                                    Text("\(win.logical_rect.width)×\(win.logical_rect.height)")
                                        .font(.system(size: 11, design: .monospaced))
                                        .foregroundStyle(.secondary)
                                }
                                Spacer()
                                Button {
                                    model.openRemoteWindow(win)
                                } label: {
                                    Text(i18n.t("card.connect.open"))
                                        .font(.system(size: 11.5, weight: .medium))
                                        .padding(.horizontal, 10)
                                        .padding(.vertical, 4.5)
                                }
                                .buttonStyle(AppleGlassButtonStyle(cornerRadius: 7))
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 8.5)

                            if idx < model.remoteWindows.count - 1 {
                                Rectangle()
                                    .fill(hairlineColor)
                                    .frame(height: 0.5)
                                    .padding(.leading, 12)
                            }
                        }
                    }
                    .background(insetFill, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                            .strokeBorder(hairlineColor, lineWidth: 0.5)
                    )
                }
            }
        }
    }
}

// MARK: - Zoomed QR Code Modal

struct ZoomedQRSheet: View {
    @ObservedObject var model: AppModel
    @Environment(\.dismiss) private var dismiss
    private var i18n: NNI18n { model.i18n }

    var body: some View {
        ZStack {
            VisualEffectBlur(material: .popover, blendingMode: .withinWindow, state: .active)
                .ignoresSafeArea()

            VStack(spacing: 16) {
                VStack(spacing: 4) {
                    Text(i18n.t("qr.modal.title"))
                        .font(.system(size: 16, weight: .semibold))
                        .foregroundStyle(.primary)
                    Text("\(model.ticketIssuedReadOnly ? i18n.t("card.share.perm_view") : i18n.t("card.share.perm_control")) · \(i18n.t("card.share.remaining")) \(model.formattedCountdown)")
                        .font(.system(size: 12))
                        .monospacedDigit()
                        .foregroundStyle(.secondary)
                }

                if let qr = QRCodeRenderer.render(model.currentTicket, scale: 12) {
                    Image(nsImage: qr)
                        .interpolation(.none)
                        .resizable()
                        .scaledToFit()
                        .frame(width: 300, height: 300)
                        .padding(16)
                        .background(Color.white, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: 16, style: .continuous)
                                .strokeBorder(Color.black.opacity(0.06), lineWidth: 0.5)
                        )
                        .shadow(color: Color.black.opacity(0.10), radius: 10, y: 4)
                }

                HStack(spacing: 10) {
                    Button {
                        model.copyTicket()
                    } label: {
                        Text(model.justCopiedTicket ? i18n.t("card.share.copied") : i18n.t("card.share.copy"))
                            .font(.system(size: 13, weight: .semibold))
                            .padding(.horizontal, 18)
                            .padding(.vertical, 8)
                    }
                    .buttonStyle(ApplePrimaryButtonStyle(disabled: model.isTicketExpired))
                    .disabled(model.isTicketExpired)

                    Button {
                        dismiss()
                    } label: {
                        Text(i18n.t("settings.done"))
                            .font(.system(size: 13, weight: .medium))
                            .padding(.horizontal, 18)
                            .padding(.vertical, 8)
                    }
                    .buttonStyle(AppleGlassButtonStyle())
                }
            }
            .padding(24)
        }
        .frame(width: 400)
        .preferredColorScheme(AppearanceOverride.colorScheme)
    }
}

// MARK: - Standalone Native macOS Sequoia System Settings Window (⌘,)

struct SettingsWindowView: View {
    @ObservedObject var model: AppModel
    @Environment(\.colorScheme) private var colorScheme
    private var i18n: NNI18n { model.i18n }

    private var hairline: Color {
        colorScheme == .dark ? Color.white.opacity(0.10) : Color.black.opacity(0.08)
    }

    private var groupFill: Color {
        colorScheme == .dark ? Color.white.opacity(0.06) : Color.white.opacity(0.84)
    }

    private var activeDiag: NNNatDiagnostics? {
        switch model.diagSource {
        case .host: return model.hostNatDiag
        case .controller: return model.controllerNatDiag
        }
    }

    private var formattedUpdatedAt: String {
        guard let ts = model.diagUpdatedAt else { return "" }
        let df = DateFormatter()
        df.dateFormat = "HH:mm:ss"
        return "\(i18n.t("diag.updated_at")) \(df.string(from: ts))"
    }

    var body: some View {
        HStack(spacing: 0) {
            // 左侧原生毛玻璃边栏（顶留红黄绿灯安全空间，无重复 Logo）
            VStack(alignment: .leading, spacing: 4) {
                sidebarRow(.network, icon: "network", badgeColor: .blue, title: i18n.t("settings.tab.network"))
                sidebarRow(.media, icon: "sparkles.tv", badgeColor: .indigo, title: i18n.t("settings.tab.media"))
                sidebarRow(.system, icon: "gearshape.fill", badgeColor: .gray, title: i18n.t("settings.tab.system"))
                sidebarRow(.security, icon: "lock.shield.fill", badgeColor: .green, title: i18n.t("settings.tab.security"))

                Spacer()

                let curVer = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "0.1.0"
                Text("NNRemote v\(curVer)")
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(.tertiary)
                    .padding(.horizontal, 10)
                    .padding(.bottom, 14)
            }
            .padding(.top, 46)
            .padding(.horizontal, 10)
            .frame(width: 192)
            .frame(maxHeight: .infinity)
            .background(
                VisualEffectBlur(material: .sidebar, blendingMode: .behindWindow, state: .active)
                    .ignoresSafeArea()
            )

            Rectangle()
                .fill(hairline)
                .frame(width: 0.5)

            // 右侧系统设置分组详情区（由原生窗口关闭钮关闭，无突兀蓝“完成”钮）
            VStack(spacing: 0) {
                HStack {
                    Text(currentTabTitle)
                        .font(.system(size: 16, weight: .semibold))
                        .foregroundStyle(.primary)
                    Spacer()
                }
                .padding(.horizontal, 22)
                .frame(height: 50)

                Rectangle()
                    .fill(hairline)
                    .frame(height: 0.5)

                ScrollView {
                    VStack(alignment: .leading, spacing: 14) {
                        switch model.settingsTab {
                        case .network: networkSettingsTab
                        case .media: mediaSettingsTab
                        case .system: systemSettingsTab
                        case .security: securitySettingsTab
                        }
                    }
                    .padding(20)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(
                VisualEffectBlur(material: .underWindowBackground, blendingMode: .behindWindow, state: .active)
                    .ignoresSafeArea()
            )
        }
        .ignoresSafeArea(.container, edges: .top)
        .frame(width: 680, height: 500)
        .background(WindowChromeConfigurator(clearInitialFocus: true, useUnifiedToolbar: false))
        .preferredColorScheme(AppearanceOverride.colorScheme)
        .onAppear {
            model.refreshDiagnostics()
        }
    }

    private var currentTabTitle: String {
        switch model.settingsTab {
        case .network: return i18n.t("settings.tab.network")
        case .media: return i18n.t("settings.tab.media")
        case .system: return i18n.t("settings.tab.system")
        case .security: return i18n.t("settings.tab.security")
        }
    }

    private func sidebarRow(
        _ tab: AppModel.SettingsTab,
        icon: String,
        badgeColor: Color,
        title: String
    ) -> some View {
        let active = model.settingsTab == tab
        return Button {
            model.settingsTab = tab
        } label: {
            HStack(spacing: 9) {
                ZStack {
                    RoundedRectangle(cornerRadius: 6, style: .continuous)
                        .fill(active ? Color.white.opacity(0.22) : badgeColor)
                        .frame(width: 22, height: 22)
                    Image(systemName: icon)
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(.white)
                }
                Text(title)
                    .font(.system(size: 13, weight: active ? .semibold : .regular))
                    .foregroundStyle(active ? Color.white : .primary)
                    .lineLimit(1)
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 6)
            .background(
                active ? Color.accentColor : Color.clear,
                in: RoundedRectangle(cornerRadius: 7, style: .continuous)
            )
        }
        .buttonStyle(.plain)
    }

    private func settingsGroup<Content: View>(@ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            content()
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(groupFill, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(hairline, lineWidth: 0.5)
        )
    }

    private var groupDivider: some View {
        Rectangle()
            .fill(hairline)
            .frame(height: 0.5)
            .padding(.vertical, 10)
    }

    // Tab 1: Network & NAT
    private var networkSettingsTab: some View {
        VStack(alignment: .leading, spacing: 14) {
            settingsGroup {
                VStack(alignment: .leading, spacing: 9) {
                    HStack {
                        Text(i18n.t("policy.label"))
                            .font(.system(size: 13, weight: .medium))
                        Spacer()
                        Picker(i18n.t("policy.label"), selection: $model.policy) {
                            ForEach(NNNetworkPolicy.allCases) { p in
                                Text(i18n.policyName(p)).tag(p)
                            }
                        }
                        .labelsHidden()
                        .frame(maxWidth: 260)
                    }
                    Text(i18n.policyDesc(model.policy))
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                        .lineSpacing(1.5)

                    if model.policy == .allowSelfHostedWan {
                        groupDivider
                        TextField(i18n.t("relay.placeholder"), text: $model.relayUrl)
                            .textFieldStyle(.roundedBorder)
                    }
                }
            }

            settingsGroup {
                HStack {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(i18n.t("host.udp_port"))
                            .font(.system(size: 13, weight: .medium))
                        Text(model.hostRunning ? i18n.t("host.udp_port.hint_locked") : i18n.t("host.udp_port.hint"))
                            .font(.system(size: 11.5))
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    TextField(i18n.t("host.udp_port.ph"), text: $model.hostUdpPortText)
                        .font(.system(size: 12.5, design: .monospaced))
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 96)
                        .disabled(model.hostRunning)
                }
            }

            settingsGroup {
                VStack(alignment: .leading, spacing: 9) {
                    HStack(spacing: 8) {
                        Text(i18n.t("diag.title"))
                            .font(.system(size: 12.5, weight: .semibold))
                            .foregroundStyle(.secondary)

                        Spacer()

                        if model.hostRunning && model.controllerConnected {
                            Picker("", selection: $model.diagSource) {
                                Text(i18n.t("diag.source.host")).tag(AppModel.DiagSource.host)
                                Text(i18n.t("diag.source.ctrl")).tag(AppModel.DiagSource.controller)
                            }
                            .pickerStyle(.segmented)
                            .labelsHidden()
                            .frame(width: 164)
                        }

                        Button {
                            model.refreshDiagnostics()
                        } label: {
                            Image(systemName: "arrow.clockwise")
                                .font(.system(size: 11))
                        }
                        .buttonStyle(.plain)
                        .foregroundStyle(.secondary)
                        .accessibilityLabel(i18n.t("btn.refresh"))
                    }

                    if let diag = activeDiag {
                        VStack(alignment: .leading, spacing: 6) {
                            diagRow(i18n.t("diag.row.status"), i18n.natDiagText(diag.diag_code), monospaced: false)
                            diagRow(i18n.t("diag.row.udp"), ":\(String(diag.local_udp_port))  (UPnP/NAT-PMP: \(diag.portmapper_enabled ? "ON" : "OFF"))", monospaced: true)
                            diagRow("IPv4 / IPv6", "\(diag.udp_v4 ? "OK" : "—") / \(diag.udp_v6 ? "OK" : "—")", monospaced: true)
                            if let sym = diag.symmetric_nat {
                                diagRow(i18n.t("diag.row.nat"), sym ? "Symmetric NAT" : "Cone NAT (P2P Friendly)", monospaced: false)
                            }
                            if let g4 = diag.global_v4 {
                                diagRow(i18n.t("diag.row.public_ip"), g4, monospaced: true)
                            }
                            if let relay = diag.preferred_relay {
                                diagRow(i18n.t("diag.row.relay"), relay, monospaced: true)
                            }
                            if !formattedUpdatedAt.isEmpty {
                                Text(formattedUpdatedAt)
                                    .font(.system(size: 11))
                                    .monospacedDigit()
                                    .foregroundStyle(.tertiary)
                                    .padding(.top, 2)
                            }
                        }
                    } else {
                        Text(i18n.t("diag.idle"))
                            .font(.system(size: 12))
                            .foregroundStyle(.secondary)
                    }
                }
            }
        }
    }

    /// 自然语言值用系统标准字体（避免中文回退等宽发粗），仅端口/IP/URL 用 `.monospaced`。
    private func diagRow(_ k: String, _ v: String, monospaced: Bool) -> some View {
        HStack(alignment: .top) {
            Text(k)
                .font(.system(size: 12))
                .foregroundStyle(.secondary)
                .frame(width: 96, alignment: .leading)
            Text(v)
                .font(monospaced ? .system(size: 12, design: .monospaced) : .system(size: 12))
                .monospacedDigit()
                .foregroundStyle(.primary)
                .textSelection(.enabled)
        }
    }

    // Tab 2: Media & Display (Parsec / UU Remote style)
    private var mediaSettingsTab: some View {
        VStack(alignment: .leading, spacing: 14) {
            settingsGroup {
                HStack {
                    Text(i18n.t("media.res_on_connect"))
                        .font(.system(size: 13, weight: .medium))
                    Spacer()
                    Picker(i18n.t("media.res_on_connect"), selection: $model.resolutionMode) {
                        ForEach(NNResolutionMode.allCases) { mode in
                            Text(mode.label(using: i18n)).tag(mode)
                        }
                    }
                    .labelsHidden()
                    .frame(width: 230)
                }
                groupDivider
                settingsToggleRow(i18n.t("media.res.restore_disconnect"), isOn: $model.restoreDisplayOnDisconnect)
                groupDivider
                HStack {
                    Text(i18n.t("media.view_mode"))
                        .font(.system(size: 13, weight: .medium))
                    Spacer()
                    Picker(i18n.t("media.view_mode"), selection: $model.viewScaleMode) {
                        Text(i18n.t("view.fit")).tag(NNViewScaleMode.fit)
                        Text(i18n.t("view.fill")).tag(NNViewScaleMode.fill)
                        Text(i18n.t("view.original")).tag(NNViewScaleMode.original)
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                    .frame(width: 220)
                }
            }

            settingsGroup {
                HStack {
                    Text(i18n.t("media.fps"))
                        .font(.system(size: 13, weight: .medium))
                    Spacer()
                    Picker(i18n.t("media.fps"), selection: $model.targetFps) {
                        Text("30 FPS").tag(UInt32(30))
                        Text("60 FPS").tag(UInt32(60))
                        Text("120 FPS").tag(UInt32(120))
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                    .frame(width: 220)
                }
                groupDivider
                HStack {
                    Text(i18n.t("media.bitrate"))
                        .font(.system(size: 13, weight: .medium))
                    Spacer()
                    Picker(i18n.t("media.bitrate"), selection: $model.maxBitrateMbps) {
                        Text(i18n.t("media.bitrate.auto")).tag(UInt32(0))
                        Text("10 Mbps").tag(UInt32(10))
                        Text("20 Mbps").tag(UInt32(20))
                        Text("35 Mbps").tag(UInt32(35))
                        Text("50 Mbps").tag(UInt32(50))
                    }
                    .labelsHidden()
                    .frame(width: 190)
                }
                groupDivider
                settingsToggleRow(i18n.t("media.remote_cursor"), isOn: $model.showRemoteCursor)
                groupDivider
                VStack(alignment: .leading, spacing: 8) {
                    Text(i18n.t("media.codec"))
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(.secondary)
                    Picker(i18n.t("media.codec"), selection: $model.preferH264Only) {
                        Text(i18n.t("media.codec.auto")).tag(false)
                        Text(i18n.t("media.codec.h264")).tag(true)
                    }
                    .labelsHidden()
                    .pickerStyle(.radioGroup)
                }
            }

            settingsGroup {
                VStack(alignment: .leading, spacing: 9) {
                    Text(i18n.t("hud.section"))
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(.secondary)

                    HStack {
                        Text(i18n.t("hud.mode"))
                            .font(.system(size: 13, weight: .medium))
                        Spacer()
                        Picker(i18n.t("hud.mode"), selection: $model.statsOverlayMode) {
                            Text(i18n.t("hud.mode.off")).tag(NNStatsOverlayMode.off)
                            Text(i18n.t("hud.mode.compact")).tag(NNStatsOverlayMode.compact)
                            Text(i18n.t("hud.mode.detailed")).tag(NNStatsOverlayMode.detailed)
                        }
                        .pickerStyle(.segmented)
                        .labelsHidden()
                        .frame(width: 230)
                    }

                    groupDivider

                    HStack {
                        Text(i18n.t("hud.position"))
                            .font(.system(size: 13, weight: .medium))
                        Spacer()
                        Picker(i18n.t("hud.position"), selection: $model.statsOverlayPosition) {
                            Text(i18n.t("hud.pos.top_left")).tag(NNStatsOverlayPosition.topLeft)
                            Text(i18n.t("hud.pos.top_center")).tag(NNStatsOverlayPosition.topCenter)
                            Text(i18n.t("hud.pos.top_right")).tag(NNStatsOverlayPosition.topRight)
                            Text(i18n.t("hud.pos.bottom_left")).tag(NNStatsOverlayPosition.bottomLeft)
                            Text(i18n.t("hud.pos.bottom_right")).tag(NNStatsOverlayPosition.bottomRight)
                        }
                        .labelsHidden()
                        .frame(width: 190)
                        .disabled(model.statsOverlayMode == .off)
                    }

                    groupDivider

                    HStack(spacing: 12) {
                        Text(i18n.t("hud.opacity"))
                            .font(.system(size: 13, weight: .medium))
                        Slider(value: $model.statsOverlayOpacity, in: 0.35...0.95, step: 0.05)
                            .disabled(model.statsOverlayMode == .off)
                        Text("\(Int(model.statsOverlayOpacity * 100))%")
                            .font(.system(size: 12, design: .monospaced))
                            .foregroundStyle(.secondary)
                            .frame(width: 38, alignment: .trailing)
                    }

                    Text(i18n.t("hud.shortcut_hint"))
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                }
            }

            settingsGroup {
                settingsToggleRow(i18n.t("audio.sync"), isOn: $model.audioEnabled)
                groupDivider
                settingsToggleRow(i18n.t("clipboard.sync"), isOn: $model.clipboardSyncEnabled)
                groupDivider
                settingsToggleRow(i18n.t("ctrl.auto_reconnect"), isOn: $model.autoReconnectEnabled)
            }

            settingsGroup {
                HStack {
                    Text(i18n.t("lang.label"))
                        .font(.system(size: 13, weight: .medium))
                    Spacer()
                    Picker(i18n.t("lang.label"), selection: $model.languagePref) {
                        ForEach(NNLanguagePref.allCases) { lang in
                            Text(lang.label(using: i18n)).tag(lang)
                        }
                    }
                    .labelsHidden()
                    .frame(width: 170)
                }
            }
        }
    }

    // Tab 3: System & Unattended
    private var systemSettingsTab: some View {
        VStack(alignment: .leading, spacing: 14) {
            settingsGroup {
                settingsToggleRow(i18n.t("app.launch_login"), isOn: $model.launchAtLogin)
                groupDivider
                settingsToggleRow(i18n.t("host.autostart"), isOn: $model.autoStartHost)
                groupDivider
                settingsToggleRow(i18n.t("host.active.show_banner"), isOn: $model.showHostControlBanner)
            }

            settingsGroup {
                HStack {
                    Label(
                        model.permissions.screenRecordingGranted ? i18n.t("perm.screen.ok") : i18n.t("perm.screen.missing"),
                        systemImage: model.permissions.screenRecordingGranted ? "checkmark.circle.fill" : "exclamationmark.triangle.fill"
                    )
                    .font(.system(size: 13))
                    .foregroundStyle(model.permissions.screenRecordingGranted ? .green : .orange)
                    Spacer()
                    if !model.permissions.screenRecordingGranted {
                        Button(i18n.t("perm.screen.req")) { MacPermissionStatus.requestScreenRecording() }
                            .controlSize(.small)
                    }
                }
                groupDivider
                HStack {
                    Label(
                        model.permissions.accessibilityGranted ? i18n.t("perm.acc.ok") : i18n.t("perm.acc.missing"),
                        systemImage: model.permissions.accessibilityGranted ? "checkmark.circle.fill" : "exclamationmark.triangle.fill"
                    )
                    .font(.system(size: 13))
                    .foregroundStyle(model.permissions.accessibilityGranted ? .green : .orange)
                    Spacer()
                    if !model.permissions.accessibilityGranted {
                        Button(i18n.t("perm.acc.req")) { MacPermissionStatus.requestAccessibilityPrompt() }
                            .controlSize(.small)
                    }
                }
                groupDivider
                HStack {
                    Spacer()
                    Button(i18n.t("btn.refresh")) { model.refreshPermissions() }
                        .controlSize(.small)
                }
            }

            settingsGroup {
                SettingsAutoUpdateSection(
                    updater: model.updater,
                    i18n: i18n,
                    hairline: hairline,
                    onOpenDownloads: { model.revealDownloadsFolder() }
                )
                if !model.statusLog.isEmpty {
                    Text(model.statusLog)
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                        .padding(.top, 8)
                }
            }
        }
    }

    // Tab 4: Security & Devices
    private var securitySettingsTab: some View {
        VStack(alignment: .leading, spacing: 14) {
            settingsGroup {
                settingsToggleRow(i18n.t("host.readonly"), isOn: Binding(
                    get: { model.readOnlyTicket },
                    set: { model.setShareReadOnly($0) }
                ))
                groupDivider
                HStack {
                    Text(i18n.t("sec.ticket_ttl"))
                        .font(.system(size: 13, weight: .medium))
                    Spacer()
                    Picker(i18n.t("sec.ticket_ttl"), selection: $model.ticketTtlSecs) {
                        Text("5 min").tag(UInt64(300))
                        Text("15 min").tag(UInt64(900))
                        Text("60 min").tag(UInt64(3600))
                    }
                    .labelsHidden()
                    .frame(width: 110)
                }
            }

            if !model.hostEndpointId.isEmpty {
                settingsGroup {
                    VStack(alignment: .leading, spacing: 6) {
                        Text(i18n.t("sec.endpoint_id"))
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(.secondary)
                        HStack {
                            Text(model.hostEndpointId)
                                .font(.system(size: 11.5, design: .monospaced))
                                .foregroundStyle(.primary)
                                .textSelection(.enabled)
                                .lineLimit(1)
                                .truncationMode(.middle)
                            Spacer()
                            Button(model.justCopiedId ? i18n.t("card.share.copied") : i18n.t("sec.copy_id")) {
                                model.copyHostEndpointId()
                            }
                            .controlSize(.small)
                        }
                    }
                }
            }

            settingsGroup {
                VStack(alignment: .leading, spacing: 8) {
                    Text("\(i18n.t("card.share.devices_btn")) (\(model.authorizedControllers.filter { !$0.revoked }.count))")
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(.secondary)
                    if model.authorizedControllers.isEmpty {
                        Text(i18n.t("sec.no_devices"))
                            .font(.system(size: 12))
                            .foregroundStyle(.secondary)
                    } else {
                        ForEach(Array(model.authorizedControllers.enumerated()), id: \.element.id) { idx, c in
                            HStack {
                                VStack(alignment: .leading, spacing: 1.5) {
                                    Text(c.label).font(.system(size: 13, weight: .medium))
                                    Text(String(c.controller_id.prefix(16)) + "…")
                                        .font(.system(size: 11, design: .monospaced))
                                        .foregroundStyle(.secondary)
                                }
                                Spacer()
                                if c.revoked {
                                    Text(i18n.t("host.revoked"))
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                } else {
                                    Button(i18n.t("host.revoke")) {
                                        model.revokeController(c.controller_id)
                                    }
                                    .controlSize(.small)
                                    .tint(.red)
                                }
                            }
                            if idx < model.authorizedControllers.count - 1 {
                                groupDivider
                            }
                        }
                    }
                }
            }
        }
    }

    private func settingsToggleRow(_ title: String, isOn: Binding<Bool>) -> some View {
        HStack {
            Text(title)
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(.primary)
            Spacer()
            Toggle(title, isOn: isOn)
                .toggleStyle(.switch)
                .controlSize(.small)
                .labelsHidden()
        }
    }
}

final class NNAppDelegate: NSObject, NSApplicationDelegate {
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        // 保持顶部菜单栏托盘常驻，关窗不杀后台被控服务
        return false
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.regular)
        let minimized = CommandLine.arguments.contains("--minimized")
        DispatchQueue.main.async {
            for w in NSApp.windows {
                w.appearance = AppearanceOverride.nsAppearance
                w.isOpaque = false
                w.backgroundColor = .clear
                w.titlebarAppearsTransparent = true
                w.titleVisibility = .hidden
                w.styleMask.insert(.fullSizeContentView)
                w.isMovableByWindowBackground = true
                if minimized {
                    w.orderOut(nil)
                } else {
                    w.makeKeyAndOrderFront(nil)
                }
            }
            if !minimized {
                NSApp.activate(ignoringOtherApps: true)
            }
        }
    }
}

@main
struct NNRemoteApp: App {
    @NSApplicationDelegateAdaptor(NNAppDelegate.self) var appDelegate
    @StateObject private var model = AppModel()
    @Environment(\.openWindow) private var openWindow

    private var i18n: NNI18n { model.i18n }

    var body: some Scene {
        Window("NNRemote", id: "main") {
            ContentView(model: model)
        }
        .windowToolbarStyle(.unified(showsTitle: false))
        .defaultSize(width: 860, height: 540)
        .commands {
            CommandGroup(replacing: .appSettings) {
                Button(i18n.t("settings.menu_item")) {
                    model.openSettings(tab: model.settingsTab)
                    openWindow(id: "settings")
                    NSApp.activate(ignoringOtherApps: true)
                }
                .keyboardShortcut(",", modifiers: .command)
            }
            CommandGroup(after: .toolbar) {
                Button(i18n.t("hud.btn_tooltip")) {
                    model.cycleStatsOverlayMode()
                }
                .keyboardShortcut("o", modifiers: [.command, .shift])
            }
        }

        Window(i18n.t("settings.title"), id: "settings") {
            SettingsWindowView(model: model)
        }
        .windowStyle(.hiddenTitleBar)
        .windowResizability(.contentSize)

        MenuBarExtra {
            Text(model.hostRunning ? i18n.t("tray.host_running") : i18n.t("tray.host_stopped"))
            if model.hostRunning && !model.activeHostSessions.isEmpty {
                Divider()
                ForEach(model.activeHostSessions) { sess in
                    let name = sess.client_label.isEmpty ? String(sess.peer_id.prefix(10)) : sess.client_label
                    Text("\(sess.read_only ? i18n.t("host.active.view_title") : i18n.t("host.active.banner_title")) \(name) · ↑ \(formatBitrateBps(sess.tx_bps))")
                    Button("\(i18n.t("host.active.disconnect")): \(name)") {
                        model.disconnectHostSession(sess.session_id)
                    }
                }
            }
            Divider()
            Button(i18n.t("tray.show")) {
                openWindow(id: "main")
                NSApp.activate(ignoringOtherApps: true)
            }
            if model.hostRunning {
                Button(i18n.t("card.share.copy")) { model.copyTicket() }
                Button(i18n.t("card.share.new_code")) { model.reissueTicket() }
                Button(i18n.t("card.share.stop")) { model.stopHost() }
            } else {
                Button(i18n.t("card.share.start")) { model.startHost() }
            }
            Divider()
            Button(i18n.t("file.open_downloads")) { model.revealDownloadsFolder() }
            Button(i18n.t("settings.menu_item")) {
                openWindow(id: "settings")
                NSApp.activate(ignoringOtherApps: true)
            }
            if model.updater.hasActionableUpdate {
                Button(i18n.t("update.modal_title")) {
                    openWindow(id: "main")
                    NSApp.activate(ignoringOtherApps: true)
                    model.updater.showUpdateSheet = true
                }
            } else {
                Button(i18n.t("update.check")) { model.checkForUpdates() }
            }
            Divider()
            Button(i18n.t("tray.quit")) {
                model.stopHost()
                model.disconnectController()
                NSApp.terminate(nil)
            }
        } label: {
            Image(nsImage: TrayIconRenderer.makeH2TemplateImage())
        }
    }
}

/// 设置页「自动更新与版本管理」独立子视图（绑定 `NNAutoUpdater` 持久化开关、频率、镜像源、下载校验进度与一键安装）。
private struct SettingsAutoUpdateSection: View {
    @ObservedObject var updater: NNAutoUpdater
    @ObservedObject var i18n: NNI18n
    let hairline: Color
    let onOpenDownloads: () -> Void

    private var lastCheckedText: String {
        guard let dt = updater.lastCheckedAt else { return i18n.t("update.never_checked") }
        let df = DateFormatter()
        df.dateStyle = .short
        df.timeStyle = .short
        return df.string(from: dt)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text(i18n.t("update.section"))
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(.secondary)
                Spacer()
                Text("v\(updater.currentVersion)")
                    .font(.system(size: 11.5, design: .monospaced))
                    .foregroundStyle(.secondary)
            }

            HStack {
                Text(i18n.t("update.auto_check"))
                    .font(.system(size: 13, weight: .medium))
                Spacer()
                Toggle("", isOn: $updater.autoCheckEnabled)
                    .toggleStyle(.switch)
                    .controlSize(.small)
                    .labelsHidden()
            }

            Rectangle().fill(hairline).frame(height: 0.5)

            HStack {
                Text(i18n.t("update.frequency"))
                    .font(.system(size: 13, weight: .medium))
                Spacer()
                Picker(i18n.t("update.frequency"), selection: $updater.frequency) {
                    Text(i18n.t("update.freq.startup")).tag(NNUpdateFrequency.startup)
                    Text(i18n.t("update.freq.daily")).tag(NNUpdateFrequency.daily)
                    Text(i18n.t("update.freq.weekly")).tag(NNUpdateFrequency.weekly)
                    Text(i18n.t("update.freq.manual")).tag(NNUpdateFrequency.manual)
                }
                .labelsHidden()
                .frame(width: 150)
                .disabled(!updater.autoCheckEnabled)
            }

            Rectangle().fill(hairline).frame(height: 0.5)

            HStack {
                Text(i18n.t("update.auto_download"))
                    .font(.system(size: 13, weight: .medium))
                Spacer()
                Toggle("", isOn: $updater.autoDownloadEnabled)
                    .toggleStyle(.switch)
                    .controlSize(.small)
                    .labelsHidden()
                    .disabled(!updater.autoCheckEnabled)
            }

            Rectangle().fill(hairline).frame(height: 0.5)

            VStack(alignment: .leading, spacing: 5) {
                Text(i18n.t("update.mirror_label"))
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(.secondary)
                TextField(i18n.t("update.mirror_ph"), text: $updater.customMirrorUrl)
                    .font(.system(size: 12, design: .monospaced))
                    .textFieldStyle(.roundedBorder)
            }

            if !updater.skippedVersion.isEmpty {
                HStack(spacing: 8) {
                    Text("\(i18n.t("update.skipped_badge")): v\(updater.skippedVersion)")
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                    Button(i18n.t("update.clear_skipped")) {
                        updater.clearSkippedVersion()
                    }
                    .controlSize(.mini)
                }
            }

            Rectangle().fill(hairline).frame(height: 0.5)

            phaseInlineView

            HStack(spacing: 8) {
                Button(action: onOpenDownloads) {
                    Label(i18n.t("file.open_downloads"), systemImage: "folder")
                }
                .controlSize(.small)

                Spacer()

                Text("\(i18n.t("update.last_checked")): \(lastCheckedText)")
                    .font(.system(size: 11))
                    .foregroundStyle(.tertiary)

                actionButton
            }
        }
    }

    @ViewBuilder
    private var phaseInlineView: some View {
        switch updater.phase {
        case .checking:
            HStack(spacing: 6) {
                ProgressView().controlSize(.small)
                Text(i18n.t("update.checking"))
                    .font(.system(size: 12))
                    .foregroundStyle(.secondary)
            }
        case .upToDate(let v):
            Label("\(i18n.t("update.latest")) (v\(v))", systemImage: "checkmark.circle.fill")
                .font(.system(size: 12))
                .foregroundStyle(.green)
        case .available(let info):
            HStack {
                Label("\(i18n.t("update.available")): v\(info.latest_version)", systemImage: "sparkles")
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(Color.accentColor)
                Spacer()
                Button(i18n.t("update.download_btn")) {
                    updater.showUpdateSheet = true
                    updater.startDownload(info)
                }
                .controlSize(.small)
            }
        case .downloading(_, let p, let recv, let total):
            VStack(alignment: .leading, spacing: 4) {
                ProgressView(value: p)
                HStack {
                    Text(i18n.t("update.downloading"))
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                    Spacer()
                    let rStr = formatByteSize(UInt64(max(0, recv)))
                    let tStr = total > 0 ? " / \(formatByteSize(UInt64(total)))" : ""
                    Text("\(rStr)\(tStr) (\(Int(p * 100))%)")
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(.secondary)
                }
            }
        case .verifying:
            HStack(spacing: 6) {
                ProgressView().controlSize(.small)
                Text(i18n.t("update.verifying"))
                    .font(.system(size: 12))
                    .foregroundStyle(.secondary)
            }
        case .readyToInstall(let info, _, _):
            HStack {
                Label("\(i18n.t("update.ready_install")) (v\(info.latest_version))", systemImage: "checkmark.shield.fill")
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(.green)
                Spacer()
                Button(i18n.t("update.install_now")) {
                    updater.installDownloadedUpdate()
                }
                .controlSize(.small)
            }
        case .failed(let msg, _):
            Label(msg, systemImage: "exclamationmark.triangle.fill")
                .font(.system(size: 11.5))
                .foregroundStyle(.orange)
        case .idle:
            EmptyView()
        }
    }

    @ViewBuilder
    private var actionButton: some View {
        switch updater.phase {
        case .readyToInstall:
            Button(i18n.t("update.install_now")) {
                updater.installDownloadedUpdate()
            }
            .controlSize(.small)
        case .available:
            Button(i18n.t("update.modal_title")) {
                updater.showUpdateSheet = true
            }
            .controlSize(.small)
        default:
            Button(i18n.t("update.check")) {
                updater.checkForUpdates(userInitiated: true)
            }
            .controlSize(.small)
        }
    }
}
