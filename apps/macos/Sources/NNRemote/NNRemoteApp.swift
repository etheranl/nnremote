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

/// 每次订阅独占一个解码器，核心层的单路消费线程同步交接压缩帧。
final class WindowPlayback: @unchecked Sendable {
    let timeline: VideoTimeline
    private let decoder = VideoToolboxDecoder(onDecodedFrame: { _, _ in })
    private let renderer: MetalVideoRenderer
    private let onGeometryEpoch: (@Sendable (UInt64) -> Void)?
    private let submitLock = NSLock()

    init(
        _ bridge: NNControllerBridge,
        epoch: UInt64,
        renderer: MetalVideoRenderer,
        onGeometryEpoch: (@Sendable (UInt64) -> Void)? = nil
    ) {
        self.renderer = renderer
        self.onGeometryEpoch = onGeometryEpoch
        timeline = VideoTimeline(connection: bridge.connectionID, window: epoch)
        renderer.bind(timeline)
    }

    func consume(_ frame: NNReceivedVideoFrame) {
        submitLock.withLock {
            let reset = timeline.needsNewDecoder
            guard timeline.received(frame) else { return }
            onGeometryEpoch?(frame.geometryEpoch)
            if reset { decoder.invalidate() }
            decoder.decode(frame) { [weak self] id, buffer, ms in
                guard let self else { return }
                guard let buffer else {
                    self.timeline.lost(id)
                    return
                }
                guard self.timeline.decoded(id, milliseconds: ms) else { return }
                self.renderer.submit(buffer, id: id, timeline: self.timeline)
            }
        }
    }

    func stop() {
        timeline.invalidate()
        DispatchQueue.global(qos: .userInitiated).async { [self] in
            submitLock.withLock { decoder.invalidate() }
        }
    }
}

/// 单个远端应用窗口/显示器对应的独立原生 `NSWindow` 控制器（支持断线重连后热换绑新 `windowEpoch`、拖放传文件、Parsec 风格实时性能看板与标题栏分辨率/缩放/画面适配快捷切换）。
@MainActor
final class RemoteWindowController: NSWindowController, NSWindowDelegate, NSToolbarDelegate {
    private static let toolbarControlsID = NSToolbarItem.Identifier("dev.nnremote.remote.controls")

    let videoView: MetalVideoView
    let scopeKind: NNShareScopeKind
    let targetId: UInt64
    private(set) var playback: WindowPlayback
    let statsModel = RemoteWindowStatsModel()
    private weak var bridge: NNControllerBridge?
    private let i18n: NNI18n
    private var connectionPolicy: NNNetworkPolicy
    private(set) var windowEpoch: UInt64
    private let onClosed: (UInt64) -> Void
    private var onSelectDisplayScale: ((UInt32) -> Void)?
    private var onSelectDisplayMode: ((UInt32, UInt32, UInt32) -> Void)?
    private var onMatchClientResolution: (() -> Void)?
    private var onSelectViewScaleMode: ((NNViewScaleMode) -> Void)?
    private var onCycleOverlayMode: (() -> Void)?
    private var onHideOverlay: (() -> Void)?
    private var onToggleHdr: (() -> Void)?
    private var onToggle444: (() -> Void)?
    private var onTogglePathPopover: ((RemoteWindowController, NSView) -> Void)?

    private var overlayHostingView: PassThroughOverlayHostingView<ParsecStatsOverlayView>?
    private var statsTimer: Timer?
    private var sampling = false
    private let titlebarToolbarView = RemoteTitlebarToolbarView(frame: .zero)
    private var pathPopover: NSPopover?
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
        connectionPolicy: NNNetworkPolicy = .auto,
        i18n: NNI18n,
        bridge: NNControllerBridge,
        onFilesDropped: @escaping ([URL]) -> Void,
        onSelectDisplayScale: ((UInt32) -> Void)? = nil,
        onSelectDisplayMode: ((UInt32, UInt32, UInt32) -> Void)? = nil,
        onMatchClientResolution: (() -> Void)? = nil,
        onSelectViewScaleMode: ((NNViewScaleMode) -> Void)? = nil,
        onCycleOverlayMode: (() -> Void)? = nil,
        onHideOverlay: (() -> Void)? = nil,
        onToggleHdr: (() -> Void)? = nil,
        onToggle444: (() -> Void)? = nil,
        onTogglePathPopover: ((RemoteWindowController, NSView) -> Void)? = nil,
        onClosed: @escaping (UInt64) -> Void
    ) {
        self.scopeKind = scopeKind
        self.targetId = targetId
        self.bridge = bridge
        self.i18n = i18n
        self.connectionPolicy = connectionPolicy
        self.windowEpoch = windowEpoch
        self.onSelectDisplayScale = onSelectDisplayScale
        self.onSelectDisplayMode = onSelectDisplayMode
        self.onMatchClientResolution = onMatchClientResolution
        self.onSelectViewScaleMode = onSelectViewScaleMode
        self.onCycleOverlayMode = onCycleOverlayMode
        self.onHideOverlay = onHideOverlay
        self.onToggleHdr = onToggleHdr
        self.onToggle444 = onToggle444
        self.onTogglePathPopover = onTogglePathPopover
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

        self.playback = WindowPlayback(
            bridge,
            epoch: windowEpoch,
            renderer: view.renderer,
            onGeometryEpoch: { [weak view] epoch in
                view?.updateGeometryEpoch(epoch)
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
        win.toolbarStyle = .unifiedCompact
        win.contentView = container
        win.acceptsMouseMovedEvents = true
        win.center()
        super.init(window: win)
        win.delegate = self

        let toolbar = NSToolbar(identifier: "dev.nnremote.remote.toolbar")
        toolbar.delegate = self
        toolbar.displayMode = .iconOnly
        toolbar.allowsUserCustomization = false
        toolbar.showsBaselineSeparator = true
        win.toolbar = toolbar

        titlebarToolbarView.onTogglePathPopover = { [weak self] anchor in
            guard let self else { return }
            self.onTogglePathPopover?(self, anchor)
        }
        titlebarToolbarView.onSelectDisplayMode = { [weak self] w, h, hz in
            self?.onSelectDisplayMode?(w, h, hz)
        }
        titlebarToolbarView.onMatchClientResolution = { [weak self] in
            self?.onMatchClientResolution?()
        }
        titlebarToolbarView.onSelectDisplayScale = { [weak self] pct in
            self?.onSelectDisplayScale?(pct)
        }
        titlebarToolbarView.onSelectViewScaleMode = { [weak self] mode in
            self?.videoView.viewScaleMode = mode
            self?.onSelectViewScaleMode?(mode)
        }
        titlebarToolbarView.onToggleHdr = { [weak self] in
            self?.onToggleHdr?()
        }
        titlebarToolbarView.onToggle444 = { [weak self] in
            self?.onToggle444?()
        }
        titlebarToolbarView.onCycleOverlayMode = { [weak self] in
            self?.onCycleOverlayMode?()
        }

        win.makeFirstResponder(view)

        view.onInputEvent = { [weak self] ev in
            self?.bridge?.sendInput(ev)
        }

        // 每 0.5 秒采样网络遥测（网速 / RTT / 丢包 / BBR3 估测带宽）与硬件解码帧率
        self.statsTimer = Timer.scheduledTimer(withTimeInterval: 0.5, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.sampleVideo()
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
        titlebarToolbarView.updateOverlayMode(mode)
    }

    // MARK: - NSToolbarDelegate

    func toolbarDefaultItemIdentifiers(_ toolbar: NSToolbar) -> [NSToolbarItem.Identifier] {
        [.flexibleSpace, Self.toolbarControlsID]
    }

    func toolbarAllowedItemIdentifiers(_ toolbar: NSToolbar) -> [NSToolbarItem.Identifier] {
        [.flexibleSpace, Self.toolbarControlsID]
    }

    func toolbar(
        _ toolbar: NSToolbar,
        itemForItemIdentifier itemIdentifier: NSToolbarItem.Identifier,
        willBeInsertedIntoToolbar flag: Bool
    ) -> NSToolbarItem? {
        guard itemIdentifier == Self.toolbarControlsID else { return nil }
        let item = NSToolbarItem(itemIdentifier: itemIdentifier)
        item.view = titlebarToolbarView
        item.isBordered = false
        return item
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
        playback.stop()
        statsModel.videoStatus = nil
        playback = WindowPlayback(
            bridge,
            epoch: windowEpoch,
            renderer: videoView.renderer,
            onGeometryEpoch: { [weak view = self.videoView] epoch in
                view?.updateGeometryEpoch(epoch)
            }
        )
        window?.makeFirstResponder(videoView)
    }

    override func showWindow(_ sender: Any?) {
        super.showWindow(sender)
        window?.makeFirstResponder(videoView)
    }

    func windowDidBecomeKey(_ notification: Notification) {
        window?.makeFirstResponder(videoView)
    }

    func detachVideo() {
        playback.stop()
        videoView.renderer.bind(nil)
        statsModel.videoStatus = nil
        bridge = nil
    }

    private func sampleVideo() {
        let timeline = playback.timeline
        guard let bridge else {
            statsModel.update(telemetry: nil, media: timeline.sample())
            return
        }
        guard !sampling else { return }
        sampling = true
        let epoch = windowEpoch
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let status = bridge.videoStatus(windowEpoch: epoch)
            let telemetry = bridge.telemetry()
            let paths = bridge.paths()
            DispatchQueue.main.async {
                guard let self else { return }
                self.sampling = false
                guard self.bridge === bridge, self.playback.timeline === timeline else { return }
                if let status {
                    self.videoView.geometryEpoch = status.geometry
                    self.videoView.renderer.updateStreamColor(
                        isHdr: status.colorSpace == "hdr10_pq",
                        sdrWhiteNits: status.sdrWhiteNits
                    )
                    self.titlebarToolbarView.updateNegotiatedStatus(
                        colorSpace: status.colorSpace,
                        chroma: status.chroma
                    )
                    if let seg = status.brokenThrough, timeline.reset(through: seg) {
                        self.videoView.renderer.clear(through: seg, timeline: timeline)
                    }
                }
                self.titlebarToolbarView.updateConnectionPath(
                    policy: self.connectionPolicy,
                    paths: paths,
                    i18n: self.i18n
                )
                self.statsModel.videoStatus = status
                self.statsModel.update(telemetry: telemetry, media: timeline.sample())
                self.recoverVideoIfNeeded()
            }
        }
    }

    func updateConnectionPath(policy: NNNetworkPolicy, paths: [NNPathSnapshot]) {
        self.connectionPolicy = policy
        titlebarToolbarView.updateConnectionPath(policy: policy, paths: paths, i18n: i18n)
    }

    func togglePathPopover<Content: View>(anchor: NSView, @ViewBuilder content: () -> Content) {
        if let existing = pathPopover, existing.isShown {
            existing.performClose(nil)
            return
        }
        let popover = NSPopover()
        popover.behavior = .transient
        popover.animates = true
        popover.contentViewController = NSHostingController(rootView: content())
        popover.show(relativeTo: anchor.bounds, of: anchor, preferredEdge: .maxY)
        pathPopover = popover
    }

    func recoverVideoIfNeeded() {
        let timeline = playback.timeline
        guard let bridge else { return }
        let epoch = windowEpoch
        // RD-056: 同一活跃配置代连续 2 个 IDR 异步硬解失败时，走 VIEW 权限排除降级上报
        if let report = timeline.takeDecodeFailureReport() {
            DispatchQueue.global(qos: .userInitiated).async {
                bridge.reportDecodeFailure(
                    windowEpoch: epoch,
                    failedConfigGen: report.configGen,
                    failedCodec: report.codec
                )
            }
            return
        }
        guard timeline.takeKeyframeRequest() else { return }
        DispatchQueue.global(qos: .userInitiated).async {
            bridge.requestKeyFrame(windowEpoch: epoch)
        }
    }

    func windowDidMiniaturize(_ notification: Notification) { videoView.updateDrawable() }
    func windowDidDeminiaturize(_ notification: Notification) { videoView.updateDrawable() }

    func requestKeyFrame() {
        bridge?.requestKeyFrame(windowEpoch: windowEpoch, dueToCongestion: false)
    }

    /// 刷新远端桌面窗口原生 macOS 统一工具栏（分辨率 / DPI 缩放 / 画面适配 / HDR / 4:4:4 / HUD）。
    func updateDisplayToolbar(
        modes: NNDisplayModesInfo?,
        scale: NNDisplayScaleInfo?,
        viewScaleMode: NNViewScaleMode,
        preferHdr: Bool = false,
        prefer444: Bool = false,
        i18n: NNI18n,
        disabled: Bool = false
    ) {
        videoView.viewScaleMode = viewScaleMode
        titlebarToolbarView.update(
            modes: modes,
            scale: scale,
            viewScaleMode: viewScaleMode,
            preferHdr: preferHdr,
            prefer444: prefer444,
            overlayMode: statsModel.mode,
            i18n: i18n,
            disabled: disabled
        )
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
        resizeWorkItem?.cancel()
        let old = bridge
        detachVideo()
        onClosed(windowEpoch)
        old?.unsubscribe(windowEpoch: windowEpoch)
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
        static let prefer444 = "dev.nnremote.prefer_444"
        static let preferHdr = "dev.nnremote.prefer_hdr"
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

    @Published var policy: NNNetworkPolicy = .auto {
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
    private var suppressPrefPush = false
    @Published var showRemoteCursor: Bool = false {
        didSet {
            UserDefaults.standard.set(showRemoteCursor, forKey: PrefKeys.showRemoteCursor)
            if !suppressPrefPush { pushStreamPreferencesIfConnected(prevPrefer444: prefer444, prevPreferHdr: preferHdr) }
        }
    }
    @Published var prefer444: Bool = false {
        didSet {
            UserDefaults.standard.set(prefer444, forKey: PrefKeys.prefer444)
            syncDisplayToolbarToOpenWindows()
            if !suppressPrefPush { pushStreamPreferencesIfConnected(prevPrefer444: oldValue, prevPreferHdr: preferHdr) }
        }
    }
    @Published var preferHdr: Bool = false {
        didSet {
            UserDefaults.standard.set(preferHdr, forKey: PrefKeys.preferHdr)
            syncDisplayToolbarToOpenWindows()
            if !suppressPrefPush { pushStreamPreferencesIfConnected(prevPrefer444: prefer444, prevPreferHdr: oldValue) }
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
            hostStateLock.withLock { hostAudioEnabledMirror = audioEnabled }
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
    @Published var controllerHasInputLease: Bool = false
    @Published var isConnecting: Bool = false
    @Published var connectError: String?
    @Published var isReconnecting: Bool = false
    @Published var connectionPathBadge: String = ""
    @Published var activeConnectionPaths: [NNPathSnapshot] = []
    @Published var activeConnectionPolicy: NNNetworkPolicy = .auto
    @Published var channelHistoryByKind: [NNConnectionTransportKind: NNPathSnapshot] = [:]
    @Published var latestControllerRxBps: UInt64 = 0
    @Published var latestControllerTxBps: UInt64 = 0
    @Published var isSwitchingPolicy: Bool = false
    @Published var switchingTargetPolicy: NNNetworkPolicy? = nil
    @Published var policySwitchError: String? = nil
    @Published var isProbingChannels: Bool = false
    @Published var channelProbeReport: NNChannelProbeReport? = nil
    @Published var autoPinnedTransportPolicy: NNNetworkPolicy? = nil
    private var lastAutoTrapProbeAt: Date? = nil
    private var telemetryTickCount: Int = 0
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
    nonisolated private let captureManager = MultiCaptureManager()
    private let displayManager = MacDisplayManager()
    private let hostController = MacHostController()
    private let hostClipboard = MacClipboardSync()
    private var lastHostWindowSnapshot: [NNRemoteWindowInfo] = [] {
        didSet { hostStateLock.withLock { hostWindowsMirror = lastHostWindowSnapshot } }
    }
    private var hostTargetFps: Int = 60
    private var hostShowRemoteCursor: Bool = false
    private var activeHostSubscriptions: [UInt64: (NNShareScopeKind, UInt64, NNVideoCodec)] = [:]
    private var lastHostDisplayColorStates: [UInt64: NNTargetDisplayState] = [:]
    nonisolated private let hostStateLock = NSLock()
    nonisolated(unsafe) private var hostBridgeMirror: NNHostBridge?
    nonisolated(unsafe) private var hostWindowsMirror: [NNRemoteWindowInfo] = []
    nonisolated(unsafe) private var hostAudioEnabledMirror: Bool = true
    nonisolated(unsafe) private var hostV2Active: Bool = false

    private var controllerBridge: NNControllerBridge?
    private var pendingPreferences: Task<Void, Never>?
    private let preferenceQueue = DispatchQueue(label: "dev.nnremote.stream-preferences", qos: .userInitiated)
    private let ctrlClipboard = MacClipboardSync()
    private let audioPlayer = MacAudioPlayer()
    private var openRemoteWindows: [UInt64: RemoteWindowController] = [:]
    /// 按订阅同步交给解码线程，不经过主线程或额外的无界队列。
    nonisolated private let videoWindowLock = NSLock()
    nonisolated(unsafe) private var videoDecoderFastMap: [UInt64: WindowPlayback] = [:]
    private let hostBannerController = HostSessionBannerController()
    private var hostSessionTimer: Timer?
    private var updaterCancellable: AnyCancellable?
    private var telemetryTimer: Timer?
    private var ticketCountdownTimer: Timer?
    private(set) var activePersistedHostId: String?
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
        if savedFps >= 15 && savedFps <= 144 {
            self.targetFps = UInt32(savedFps)
        }
        let savedBr = ud.integer(forKey: PrefKeys.maxBitrateMbps)
        if savedBr >= 0 && savedBr <= 500 {
            self.maxBitrateMbps = UInt32(savedBr)
        }
        self.suppressPrefPush = true
        self.showRemoteCursor = ud.bool(forKey: PrefKeys.showRemoteCursor)
        // 默认关闭 HDR 与 4:4:4（用户可在会话工具栏或设置页一键实时开启）
        self.prefer444 = false
        self.preferHdr = false
        self.suppressPrefPush = false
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
        let hevcOk = VideoToolboxEncoder.probeHardwareEncode(codec: .hevc8BitMain, colorSpace: .sdrBt709)
        let main10HdrOk = hevcOk && VideoToolboxEncoder.probeHardwareEncode(codec: .hevc10BitMain10, colorSpace: .hdr10PqBt2020)
        let c444_8Ok = hevcOk && VideoToolboxEncoder.probeHardwareEncode(codec: .hevc8Bit444, colorSpace: .sdrBt709)
        let c444_10HdrOk = hevcOk && VideoToolboxEncoder.probeHardwareEncode(codec: .hevc10Bit444, colorSpace: .hdr10PqBt2020)
        let hostCaps = NNCodecCapabilities(
            h264_8bit: true,
            hevc_8bit_main: hevcOk,
            hevc_10bit_main10: main10HdrOk,
            max_width: 3840,
            max_height: 2160,
            max_fps: 144,
            hevc_8bit_444: c444_8Ok,
            hevc_10bit_444: c444_10HdrOk,
            hdr10_pq: main10HdrOk || c444_10HdrOk,
            max_bitrate_mbps: 500,
            max_fps_444: (c444_8Ok || c444_10HdrOk) ? 144 : 0,
            max_fps_hdr10: (main10HdrOk || c444_10HdrOk) ? 144 : 0
        )
        let parsedUdpPort = UInt16(hostUdpPortText.trimmingCharacters(in: .whitespaces)) ?? 0
        hostStateLock.withLock {
            hostAudioEnabledMirror = audioEnabled
            hostV2Active = true
        }
        guard let bridge = NNHostBridge(
            runtime: runtime,
            dataDir: appSupportDir("host"),
            policy: policy,
            relayUrl: relayUrl.isEmpty ? nil : relayUrl,
            supportHevc8Bit: hevcOk,
            udpPort: parsedUdpPort,
            capabilities: hostCaps,
            confirmedV2: true,
            delegate: self
        ) else {
            hostStateLock.withLock { hostV2Active = false }
            statusLog = i18n.t("status.host_failed")
            return
        }
        self.hostBridge = bridge
        hostStateLock.withLock { hostBridgeMirror = bridge }
        self.hostEndpointId = bridge.endpointId
        self.issueFreshTicket(on: bridge)
        self.hostRunning = true
        self.hostNatDiag = bridge.networkDiagnostics()
        self.diagUpdatedAt = Date()
        self.refreshAuthorizedControllers()
        let boundPort = hostNatDiag?.local_udp_port ?? parsedUdpPort
        self.statusLog = "\(i18n.t("status.host_started")) (HEVC=\(hevcOk ? "ON" : "H.264") HDR=\(main10HdrOk ? "ON" : "OFF") 444=\(c444_8Ok ? "ON" : "OFF"), UDP :\(String(boundPort)))"

        if clipboardSyncEnabled {
            hostClipboard.start { [weak bridge] text in
                bridge?.sendClipboardText(text)
            }
        }

        hostSessionTimer?.invalidate()
        hostSessionTimer = Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.refreshActiveHostSessions()
                self?.pollHostDisplayHdrChanges()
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
        lastHostDisplayColorStates.removeAll()
        hostStateLock.withLock {
            hostBridgeMirror = nil
            hostV2Active = false
        }
        displayManager.restoreAllDisplays()
        hostBridge?.stop()
        hostBridge = nil
        hostRunning = false
        hostNatDiag = nil
        currentTicket = ""
        authorizedControllers = []
    }

    private func pollHostDisplayHdrChanges() {
        guard let bridge = hostBridge, !activeHostSubscriptions.isEmpty else { return }
        var checkedTargets = Set<UInt64>()
        for (_, sub) in activeHostSubscriptions where sub.0 == .display {
            let targetId = sub.1
            guard checkedTargets.insert(targetId).inserted else { continue }
            let dispId = Self.resolveDisplayId(forTargetId: targetId)
            let state = ScreenCapturer.queryDisplayHdrState(displayId: dispId)
            if lastHostDisplayColorStates[targetId] != state {
                lastHostDisplayColorStates[targetId] = state
                bridge.notifyDisplayColorChange(scopeKind: .display, targetId: targetId, state: state)
            }
        }
    }

    private func currentControllerCapabilities() -> NNCodecCapabilities {
        let hevcOk = VideoToolboxDecoder.supportsHardwareHEVC
        let main10Ok = hevcOk && VideoToolboxDecoder.probeHardwareDecode(codec: .hevc10BitMain10)
        let c444_8Ok = hevcOk && VideoToolboxDecoder.probeHardwareDecode(codec: .hevc8Bit444)
        let c444_10Ok = hevcOk && VideoToolboxDecoder.probeHardwareDecode(codec: .hevc10Bit444)
        return NNCodecCapabilities(
            h264_8bit: true,
            hevc_8bit_main: hevcOk,
            hevc_10bit_main10: main10Ok,
            max_width: 3840,
            max_height: 2160,
            max_fps: 144,
            hevc_8bit_444: c444_8Ok,
            hevc_10bit_444: c444_10Ok,
            hdr10_pq: main10Ok || c444_10Ok,
            max_bitrate_mbps: 500,
            max_fps_444: (c444_8Ok || c444_10Ok) ? 144 : 0,
            max_fps_hdr10: (main10Ok || c444_10Ok) ? 144 : 0
        )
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
        let hevcOk = VideoToolboxDecoder.supportsHardwareHEVC
        let caps = currentControllerCapabilities()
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
                capabilities: caps,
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
                self.onControllerConnected(bridge, connectedPolicy: pol)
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
        let hevcOk = VideoToolboxDecoder.supportsHardwareHEVC
        let caps = currentControllerCapabilities()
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
                capabilities: caps,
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
                self.onControllerConnected(bridge, connectedPolicy: pol)
            }
        }
    }

    private func dialPersistedBridge(hostId: String) -> NNControllerBridge? {
        guard let runtime else { return nil }
        let hevcOk = VideoToolboxDecoder.supportsHardwareHEVC
        let caps = currentControllerCapabilities()
        return NNControllerBridge(
            runtime: runtime,
            dataDir: appSupportDir("controller"),
            policy: policy,
            relayUrl: relayUrl.isEmpty ? nil : relayUrl,
            persistedHostId: hostId,
            clientLabel: Host.current().localizedName ?? "macOS-NNRemote",
            supportHevc8Bit: hevcOk,
            capabilities: caps,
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
        wc.statsModel.selectedFps = targetFps
        openRemoteWindows[epoch] = wc
        videoWindowLock.lock()
        videoDecoderFastMap[epoch] = wc.playback
        videoWindowLock.unlock()
        wc.recoverVideoIfNeeded()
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
        entry?.consume(frame)
    }

    private func onControllerConnected(_ bridge: NNControllerBridge, connectedPolicy: NNNetworkPolicy? = nil) {
        self.controllerBridge = bridge
        self.controllerConnected = true
        self.isReconnecting = false
        self.activeConnectionPolicy = connectedPolicy ?? self.policy
        let hasLease = bridge.acquireInputLease(ttlMs: 30_000)
        self.controllerHasInputLease = hasLease
        if hasLease {
            let ok = bridge.setStreamPreferences(NNStreamPreferences(
                maxFps: targetFps,
                maxBitrateMbps: maxBitrateMbps,
                showRemoteCursor: showRemoteCursor,
                prefer444: prefer444,
                preferHdr: preferHdr
            ))
            if !ok && (prefer444 || preferHdr) {
                suppressPrefPush = true
                prefer444 = false
                preferHdr = false
                suppressPrefPush = false
                syncDisplayToolbarToOpenWindows()
            }
        }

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
        self.updatePathTelemetry(renewLease: false)
        self.applyInitialDisplayPreferences(on: bridge, hasLease: hasLease)
        self.statusLog = hasLease
            ? "\(i18n.t("status.connected")) (\(remoteWindows.count))"
            : "\(i18n.t("status.connected")) · \(i18n.t("status.no_input_lease"))"

        if clipboardSyncEnabled {
            ctrlClipboard.start { [weak bridge] text in
                bridge?.sendClipboardText(text)
            }
        }
        telemetryTimer?.invalidate()
        telemetryTickCount = 0
        telemetryTimer = Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { [weak self] _ in
            Task { @MainActor in
                guard let self else { return }
                self.telemetryTickCount += 1
                self.updatePathTelemetry(renewLease: self.telemetryTickCount % 4 == 0)
            }
        }
    }

    private func updatePathTelemetry(renewLease: Bool = true) {
        guard let bridge = controllerBridge else {
            connectionPathBadge = ""
            return
        }
        // 只读端无法获取输入租约，仍应保持视频订阅。
        if !bridge.isAlive {
            handleUnexpectedDisconnect()
            return
        }
        if renewLease {
            let acquired = bridge.acquireInputLease(ttlMs: 30_000)
            if acquired != controllerHasInputLease {
                controllerHasInputLease = acquired
                if !acquired {
                    statusLog = i18n.t("status.no_input_lease")
                }
            }
        }
        let paths = bridge.paths()
        let tel = bridge.telemetry()
        latestControllerRxBps = tel?.rx_bps ?? 0
        latestControllerTxBps = tel?.tx_bps ?? 0
        activeConnectionPaths = paths
        for p in paths {
            let kind = NNConnectionTransportKind.classify(isRelay: p.is_relay, remoteAddr: p.remote_addr)
            if let existing = channelHistoryByKind[kind] {
                // 优先保留当前选中路径或更低延迟的实测记录
                if p.is_selected || (!existing.is_selected && (!p.is_probed_candidate || p.rtt_ms < existing.rtt_ms)) {
                    channelHistoryByKind[kind] = p
                }
            } else {
                channelHistoryByKind[kind] = p
            }
        }
        if let sel = paths.first(where: { $0.is_selected }) ?? paths.first {
            let kind = NNConnectionTransportKind.classify(isRelay: sel.is_relay, remoteAddr: sel.remote_addr)
            let cleanAddr = NNConnectionTransportKind.cleanRemoteAddr(sel.remote_addr)
            let rttText = String(format: "%.1f ms", sel.rtt_ms)
            let liveRx = max(sel.rx_bps, latestControllerRxBps)
            let speedSuffix = liveRx > 0 ? " · ↓\(formatBitrateBps(liveRx))" : ""
            if activeConnectionPolicy == .auto {
                connectionPathBadge = "\(i18n.t("path.auto_selected")) · \(i18n.transportName(kind)) · \(rttText)\(speedSuffix) · \(cleanAddr)"
            } else {
                connectionPathBadge = "\(i18n.transportName(kind)) · \(rttText)\(speedSuffix) · \(cleanAddr)"
            }
        } else {
            connectionPathBadge = ""
        }
        for (_, wc) in openRemoteWindows {
            wc.updateConnectionPath(policy: activeConnectionPolicy, paths: paths)
        }
        controllerNatDiag = bridge.networkDiagnostics()

        // 自动模式运行时保护：若当前选中通道被 Host BBRv3 实测确认为「低延迟但低带宽」窄管子（且非空闲桌面），
        // 自动触发后台分通道短测速（60s 冷却防抖），找到带宽充裕通道后无缝 Make-Before-Break 切换。
        if activeConnectionPolicy == .auto,
           !isProbingChannels,
           !isSwitchingPolicy,
           let sel = paths.first(where: { $0.is_selected }) ?? paths.first,
           sel.is_low_bandwidth_trap {
            let cooldownOk = lastAutoTrapProbeAt.map { Date().timeIntervalSince($0) >= 60.0 } ?? true
            if cooldownOk {
                lastAutoTrapProbeAt = Date()
                probeAllChannels(autoSwitchIfInAutoMode: true)
            }
        }
    }

    /// 顺序主动探测所有可用通道（LAN / Tailscale / 公网 P2P / 自建中继）的真实带宽与空载/满载延迟。
    /// 测速走独立短连只读流，绝不中断当前画面或抢占键鼠租约；在「自动」模式下发现更优高带宽通道时自动热切换。
    func probeAllChannels(autoSwitchIfInAutoMode: Bool = true) {
        if isProbingChannels { return }
        guard let runtime else { return }
        guard let hostId = activePersistedHostId ?? knownHosts.first?.host_id else { return }

        isProbingChannels = true
        policySwitchError = nil
        let dataDir = appSupportDir("controller")
        let relay = relayUrl.isEmpty ? nil : relayUrl
        let label = Host.current().localizedName ?? "macOS-NNRemote"
        let highSpec = targetFps > 60 || prefer444 || preferHdr

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let report = runtime.probeChannels(
                dataDir: dataDir,
                hostId: hostId,
                relayUrl: relay,
                clientLabel: label,
                highSpecTarget: highSpec
            )
            DispatchQueue.main.async {
                guard let self else { return }
                self.isProbingChannels = false
                guard let report else { return }
                self.channelProbeReport = report

                // 自动模式下：若当前活跃路径是中继或低延迟窄带宽陷阱，且测速发现带宽显著更高的推荐通道，自动热切
                if autoSwitchIfInAutoMode,
                   self.controllerConnected,
                   self.activeConnectionPolicy == .auto,
                   let recRaw = report.recommended_policy_id,
                   let recPolicy = NNNetworkPolicy(rawValue: recRaw),
                   let winner = report.channels.first(where: { $0.policy_id == recRaw && $0.reachable }) {
                    let curPath = self.activeConnectionPaths.first(where: { $0.is_selected }) ?? self.activeConnectionPaths.first
                    let curKind = curPath.map { NNConnectionTransportKind.classify(isRelay: $0.is_relay, remoteAddr: $0.remote_addr) }
                    let winnerMatchesCurrent: Bool = {
                        guard let curKind else { return false }
                        switch winner.channel_kind {
                        case "lan": return curKind == .lanDirect
                        case "tailscale": return curKind == .tailscaleDirect
                        case "ipv6": return curKind == .ipv6Direct
                        case "p2p": return curKind == .p2pDirect
                        case "relay": return curKind == .relay
                        default: return false
                        }
                    }()
                    let currentIsWeak = (curPath?.is_relay == true)
                        || (curPath?.is_low_bandwidth_trap == true)
                        || report.channels.contains(where: { ch in
                            ch.reachable && ch.is_low_bandwidth_trap && {
                                switch (ch.channel_kind, curKind) {
                                case ("lan", .lanDirect), ("tailscale", .tailscaleDirect), ("ipv6", .ipv6Direct), ("p2p", .p2pDirect):
                                    return true
                                default:
                                    return false
                                }
                            }()
                        })
                    let winnerMuchFaster = winner.measured_bandwidth_bps >= 50_000_000 && !winner.is_low_bandwidth_trap
                    if !winnerMatchesCurrent && (currentIsWeak || winnerMuchFaster) {
                        self.switchConnectionPolicy(recPolicy, keepAutoIntent: true)
                    }
                }
            }
        }
    }

    /// 在主界面、远端窗口工具栏或设置面板中即时切换连接方式：
    /// - 未连接时立即生效并持久化；
    /// - 已连接时采用 Make-Before-Break 热切换：先用新策略建立新会话，成功后无缝重绑已打开的远端窗口；
    ///   若目标通道不可达则自动回滚策略，保持原连接不中断。
    /// - `keepAutoIntent == true` 时用于「自动」模式按实测带宽锁定最优底层通道（界面仍保持「自动」选项）。
    func switchConnectionPolicy(_ newPolicy: NNNetworkPolicy, keepAutoIntent: Bool = false) {
        policySwitchError = nil
        let displayPolicy: NNNetworkPolicy = keepAutoIntent ? .auto : newPolicy
        if !controllerConnected {
            policy = displayPolicy
            autoPinnedTransportPolicy = keepAutoIntent ? newPolicy : nil
            return
        }
        if isSwitchingPolicy { return }
        if !keepAutoIntent && newPolicy == activeConnectionPolicy && policy == newPolicy && autoPinnedTransportPolicy == nil {
            return
        }
        guard let runtime, let hostId = activePersistedHostId else {
            policy = displayPolicy
            return
        }

        let previousPolicy = policy
        let previousPinned = autoPinnedTransportPolicy
        policy = displayPolicy
        autoPinnedTransportPolicy = keepAutoIntent ? newPolicy : nil
        isSwitchingPolicy = true
        switchingTargetPolicy = displayPolicy
        connectGeneration += 1
        let gen = connectGeneration

        let dataDir = appSupportDir("controller")
        let relay = relayUrl.isEmpty ? nil : relayUrl
        let label = Host.current().localizedName ?? "macOS-NNRemote"
        let hevcOk = VideoToolboxDecoder.supportsHardwareHEVC
        let caps = currentControllerCapabilities()

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let newBridge = NNControllerBridge(
                runtime: runtime,
                dataDir: dataDir,
                policy: newPolicy,
                relayUrl: relay,
                persistedHostId: hostId,
                clientLabel: label,
                supportHevc8Bit: hevcOk,
                capabilities: caps,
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
                guard let self else {
                    newBridge?.disconnect()
                    return
                }
                guard self.connectGeneration == gen else {
                    newBridge?.disconnect()
                    return
                }
                self.isSwitchingPolicy = false
                self.switchingTargetPolicy = nil
                guard let newBridge else {
                    self.policy = previousPolicy
                    self.autoPinnedTransportPolicy = previousPinned
                    self.policySwitchError = "\(self.i18n.t("channel.switch_failed"))（\(self.i18n.policyName(newPolicy))）"
                    return
                }
                let existingControllers = Array(self.openRemoteWindows.values)
                for wc in existingControllers {
                    wc.detachVideo()
                }
                self.clearRemoteWindowRegistry()
                self.telemetryTimer?.invalidate()
                self.telemetryTimer = nil
                self.ctrlClipboard.stop()
                self.audioPlayer.stop()
                self.pendingPreferences?.cancel()
                self.pendingPreferences = nil
                let oldBridge = self.controllerBridge
                self.controllerBridge = nil
                oldBridge?.disconnect()

                self.onControllerConnected(newBridge, connectedPolicy: displayPolicy)
                let prefCodec: NNVideoCodec? = self.preferH264Only ? .h264_8Bit : nil
                for wc in existingControllers {
                    if let sub = newBridge.subscribe(scopeKind: wc.scopeKind, targetId: wc.targetId, preferredCodec: prefCodec) {
                        wc.rebind(bridge: newBridge, windowEpoch: sub.windowEpoch, geometryEpoch: sub.geometryEpoch)
                        wc.updateConnectionPath(policy: displayPolicy, paths: self.activeConnectionPaths)
                        self.registerRemoteWindow(wc, forEpoch: sub.windowEpoch)
                    }
                }
            }
        }
    }

    private func handleUnexpectedDisconnect() {
        for wc in openRemoteWindows.values { wc.detachVideo() }
        videoWindowLock.withLock { videoDecoderFastMap.removeAll() }
        telemetryTimer?.invalidate()
        telemetryTimer = nil
        ctrlClipboard.stop()
        audioPlayer.stop()
        pendingPreferences?.cancel()
        pendingPreferences = nil
        controllerBridge?.disconnect()
        controllerBridge = nil
        controllerConnected = false
        controllerHasInputLease = false
        connectionPathBadge = ""
        activeConnectionPaths = []
        channelHistoryByKind = [:]
        latestControllerRxBps = 0
        latestControllerTxBps = 0
        isSwitchingPolicy = false
        switchingTargetPolicy = nil
        policySwitchError = nil
        autoPinnedTransportPolicy = nil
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

    private func pushStreamPreferencesIfConnected(prevPrefer444: Bool? = nil, prevPreferHdr: Bool? = nil) {
        guard let bridge = controllerBridge else { return }
        let fallback444 = prevPrefer444 ?? prefer444
        let fallbackHdr = prevPreferHdr ?? preferHdr
        let prefs = NNStreamPreferences(
            maxFps: targetFps,
            maxBitrateMbps: maxBitrateMbps,
            showRemoteCursor: showRemoteCursor,
            prefer444: prefer444,
            preferHdr: preferHdr
        )
        for wc in openRemoteWindows.values { wc.statsModel.selectedFps = targetFps }
        pendingPreferences?.cancel()
        pendingPreferences = Task { @MainActor [weak self, weak bridge] in
            do { try await Task.sleep(nanoseconds: 150_000_000) } catch { return }
            guard let self, let bridge, self.controllerBridge === bridge else { return }
            self.preferenceQueue.async { [weak self, weak bridge] in
                let accepted = bridge?.setStreamPreferences(prefs) ?? false
                if !accepted && (prefs.prefer444 || prefs.preferHdr) {
                    DispatchQueue.main.async {
                        guard let self, self.controllerBridge === bridge else { return }
                        self.suppressPrefPush = true
                        self.prefer444 = fallback444
                        self.preferHdr = fallbackHdr
                        self.suppressPrefPush = false
                        self.syncDisplayToolbarToOpenWindows()
                        self.statusLog = "对端暂不支持所选 HDR 或 4:4:4 模式，已自动回退"
                    }
                }
            }
        }
    }

    private func applyInitialDisplayPreferences(on bridge: NNControllerBridge, hasLease: Bool) {
        let idx = UInt32(max(0, selectedDisplayIndex))
        let resMode = resolutionMode
        let restore = restoreDisplayOnDisconnect
        let fps = targetFps
        let clientSize = MacDisplayManager.primaryClientResolution()

        DispatchQueue.global(qos: .userInitiated).async { [weak self, weak bridge] in
            guard let bridge else { return }
            var modes = bridge.getDisplayModes(displayIndex: idx)
            if hasLease && modes?.supported == true {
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
                preferHdr: preferHdr,
                prefer444: prefer444,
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
        if let existing = openRemoteWindows[sub.windowEpoch] {
            existing.showWindow(nil)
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
            connectionPolicy: activeConnectionPolicy,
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
            onToggleHdr: { [weak self] in
                self?.preferHdr.toggle()
            },
            onToggle444: { [weak self] in
                self?.prefer444.toggle()
            },
            onTogglePathPopover: { [weak self] controller, anchor in
                guard let self else { return }
                controller.togglePathPopover(anchor: anchor) {
                    ConnectionChannelControlView(model: self, i18n: self.i18n, embedded: false)
                }
            },
            onClosed: { [weak self] epoch in
                self?.unregisterRemoteWindow(forEpoch: epoch)
            }
        )
        wc.updateDisplayToolbar(
            modes: remoteDisplayModes,
            scale: remoteDisplayScale,
            viewScaleMode: viewScaleMode,
            preferHdr: preferHdr,
            prefer444: prefer444,
            i18n: i18n,
            disabled: isApplyingScale
        )
        wc.updateConnectionPath(policy: activeConnectionPolicy, paths: activeConnectionPaths)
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
        if let existing = openRemoteWindows[sub.windowEpoch] {
            existing.showWindow(nil)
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
            connectionPolicy: activeConnectionPolicy,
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
            onToggleHdr: { [weak self] in
                self?.preferHdr.toggle()
            },
            onToggle444: { [weak self] in
                self?.prefer444.toggle()
            },
            onTogglePathPopover: { [weak self] controller, anchor in
                guard let self else { return }
                controller.togglePathPopover(anchor: anchor) {
                    ConnectionChannelControlView(model: self, i18n: self.i18n, embedded: false)
                }
            },
            onClosed: { [weak self] epoch in
                self?.unregisterRemoteWindow(forEpoch: epoch)
            }
        )
        wc.updateDisplayToolbar(
            modes: remoteDisplayModes,
            scale: remoteDisplayScale,
            viewScaleMode: viewScaleMode,
            preferHdr: preferHdr,
            prefer444: prefer444,
            i18n: i18n,
            disabled: isApplyingScale
        )
        wc.updateConnectionPath(policy: activeConnectionPolicy, paths: activeConnectionPaths)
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
        pendingPreferences?.cancel()
        pendingPreferences = nil
        controllerBridge?.disconnect()
        controllerBridge = nil
        controllerConnected = false
        controllerHasInputLease = false
        controllerNatDiag = nil
        connectionPathBadge = ""
        activeConnectionPaths = []
        channelHistoryByKind = [:]
        latestControllerRxBps = 0
        latestControllerTxBps = 0
        isSwitchingPolicy = false
        switchingTargetPolicy = nil
        policySwitchError = nil
        autoPinnedTransportPolicy = nil
        remoteWindows = []
        remoteDisplayScale = nil
        remoteDisplayModes = nil
        isApplyingScale = false
    }

    // MARK: - NNHostDelegate (C-ABI v2 确认式采集 + 兼容 v1)

    nonisolated private static func resolveDisplayId(forTargetId targetId: UInt64) -> UInt32 {
        var displayCount: UInt32 = 0
        CGGetActiveDisplayList(0, nil, &displayCount)
        var displays = [CGDirectDisplayID](repeating: 0, count: Int(max(1, displayCount)))
        if displayCount > 0 {
            CGGetActiveDisplayList(displayCount, &displays, &displayCount)
            displays = Array(displays.prefix(Int(displayCount)))
        }
        if let idx = Int(exactly: targetId), displays.indices.contains(idx) {
            return displays[idx]
        }
        if let direct = displays.first(where: { UInt64($0) == targetId }) {
            return direct
        }
        return CGMainDisplayID()
    }

    nonisolated func hostPrepareCapture(_ spec: NNHostCaptureSpec) -> Bool {
        let (bridgeOpt, windowsSnap, audioOn) = hostStateLock.withLock {
            (hostBridgeMirror, hostWindowsMirror, hostAudioEnabledMirror)
        }
        guard let bridge = bridgeOpt else { return false }

        let resolvedTargetId: UInt64
        switch spec.scopeKind {
        case .singleWindow:
            guard windowsSnap.contains(where: {
                $0.window_id == spec.targetId && !$0.minimized && !$0.protected_content
            }) else { return false }
            resolvedTargetId = spec.targetId
        case .display:
            resolvedTargetId = UInt64(Self.resolveDisplayId(forTargetId: spec.targetId))
        case .authorizedApp:
            return false
        }

        let fps = max(15, min(144, Int(spec.maxFps == 0 ? 60 : spec.maxFps)))
        let initialBitrate = spec.maxBitrateMbps > 0
            ? min(Int(spec.maxBitrateMbps) * 1_000_000, 120_000_000)
            : (fps > 60 ? 45_000_000 : 18_000_000)

        let onPacket: (EncodedFramePacket) -> Void = { pkt in
            bridge.pushVideoFrame(
                windowEpoch: spec.captureId,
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

        let sem = DispatchSemaphore(value: 0)
        var ok = false
        let mgr = self.captureManager
        Task.detached(priority: .userInitiated) {
            do {
                try await mgr.prepareCapture(
                    captureId: spec.captureId,
                    scopeKind: spec.scopeKind,
                    targetId: resolvedTargetId,
                    codec: spec.codec,
                    colorSpace: spec.colorSpace,
                    fps: fps,
                    initialBitrateBps: initialBitrate,
                    hideCursorInVideo: !spec.showRemoteCursor,
                    captureAudio: audioOn,
                    timeout: .milliseconds(2500),
                    onPacket: onPacket,
                    onAudioPcm: onAudio,
                    onStopped: { _ in }
                )
                ok = true
            } catch {
                NSLog("[NNRemote] Mac Host prepareCapture(%llu) failed: %@", spec.captureId, error.localizedDescription)
                ok = false
            }
            sem.signal()
        }
        if sem.wait(timeout: .now() + .milliseconds(2700)) == .timedOut {
            mgr.cancelPreparedCapture(captureId: spec.captureId)
            return false
        }
        return ok
    }

    nonisolated func hostCancelPreparedCapture(captureId: UInt64) {
        captureManager.cancelPreparedCapture(captureId: captureId)
    }

    nonisolated func hostActivateCapture(_ spec: NNHostCaptureSpec) {
        let activated = captureManager.activatePreparedCapture(captureId: spec.captureId)
        if !activated {
            hostDidReceiveSubscribe(
                windowEpoch: spec.captureId,
                scopeKind: spec.scopeKind,
                targetId: spec.targetId,
                codec: spec.codec
            )
            return
        }
        Task { @MainActor [weak self] in
            guard let self else { return }
            self.refreshAuthorizedControllers()
            self.refreshActiveHostSessions()
            if spec.scopeKind == .singleWindow {
                if let winInfo = self.lastHostWindowSnapshot.first(where: { $0.window_id == spec.targetId }) {
                    let rect = CGRect(
                        x: Int(winInfo.logical_rect.x),
                        y: Int(winInfo.logical_rect.y),
                        width: Int(winInfo.logical_rect.width),
                        height: Int(winInfo.logical_rect.height)
                    )
                    self.hostController.registerTarget(
                        windowEpoch: spec.captureId,
                        frame: rect,
                        pid: pid_t(winInfo.app_pid)
                    )
                }
            } else if spec.scopeKind == .display {
                let dispId = Self.resolveDisplayId(forTargetId: spec.targetId)
                let key = NSDeviceDescriptionKey("NSScreenNumber")
                if let screen = NSScreen.screens.first(where: {
                    ($0.deviceDescription[key] as? NSNumber)?.uint32Value == dispId
                }) {
                    self.hostController.registerTarget(windowEpoch: spec.captureId, frame: screen.frame, pid: nil)
                }
                self.lastHostDisplayColorStates[spec.targetId] = ScreenCapturer.queryDisplayHdrState(displayId: dispId)
            }
            self.activeHostSubscriptions[spec.captureId] = (spec.scopeKind, spec.targetId, spec.codec)
            let csLabel = spec.colorSpace == .hdr10PqBt2020 ? "HDR10" : "SDR"
            self.statusLog = "Streaming #\(spec.captureId) (\(spec.codec), \(csLabel), \(spec.maxFps)fps)"
        }
    }

    nonisolated func hostDidUpdateTargetBitrate(captureId: UInt64, bitrateBps: UInt32, fecRedundancyPct: UInt8) {
        captureManager.updateBitrate(windowEpoch: captureId, bitrateBps: Int(bitrateBps))
        Task { @MainActor [weak self] in
            guard let self else { return }
            let mbps = String(format: "%.1f", Double(bitrateBps) / 1_000_000.0)
            self.statusLog = "ABR #\(captureId) \(mbps) Mbps · FEC \(fecRedundancyPct)%"
        }
    }

    nonisolated func hostQueryDisplayState(scopeKind: NNShareScopeKind, targetId: UInt64) -> NNTargetDisplayState {
        let dispId: UInt32
        switch scopeKind {
        case .display:
            dispId = Self.resolveDisplayId(forTargetId: targetId)
        case .singleWindow, .authorizedApp:
            dispId = CGMainDisplayID()
        }
        return ScreenCapturer.queryDisplayHdrState(displayId: dispId)
    }

    nonisolated func hostDidReceiveSubscribe(windowEpoch: UInt64, scopeKind: NNShareScopeKind, targetId: UInt64, codec: NNVideoCodec) {
        Task { @MainActor [weak self] in
            guard let self, let bridge = self.hostBridge else { return }
            self.refreshAuthorizedControllers()
            self.refreshActiveHostSessions()

            var resolvedTargetId = targetId
            if scopeKind == .singleWindow {
                guard let winInfo = self.lastHostWindowSnapshot.first(where: {
                    $0.window_id == targetId && !$0.minimized && !$0.protected_content
                }) else { return }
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
                guard scopeKind == .display, let idx = Int(exactly: targetId) else { return }
                let screens = NSScreen.screens
                let key = NSDeviceDescriptionKey("NSScreenNumber")
                let screen = screens.indices.contains(idx) ? screens[idx] : screens.first(where: {
                    ($0.deviceDescription[key] as? NSNumber)?.uint64Value == targetId
                })
                guard let screen, let number = screen.deviceDescription[key] as? NSNumber else { return }
                resolvedTargetId = UInt64(number.uint32Value)
                let screenRect = screen.frame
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
        if hostStateLock.withLock({ hostV2Active }) {
            // v2 确认式 Host 由 nn-core 编排 prepareCapture -> activateCapture -> unsubscribe，无需重复强重启
            return
        }
        Task { @MainActor [weak self] in
            guard let self else { return }
            let nextFps = max(15, min(144, Int(prefs.maxFps == 0 ? 60 : prefs.maxFps)))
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
    @State private var showToolbarChannelPopover = false
    @State private var showCardChannelPopover = false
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
                    BrandWordmarkView(height: 14.5)
                }
                .padding(.leading, 4)
            }

            ToolbarItem(placement: .automatic) {
                Spacer()
            }

            ToolbarItemGroup(placement: .primaryAction) {
                Button {
                    showToolbarChannelPopover.toggle()
                } label: {
                    HStack(spacing: 5) {
                        Circle()
                            .fill(mainToolbarPathDotColor)
                            .frame(width: 6.5, height: 6.5)
                        Text(mainToolbarConnectionTitle)
                            .font(.system(size: 12, weight: .medium))
                            .monospacedDigit()
                            .lineLimit(1)
                        Image(systemName: "chevron.down")
                            .font(.system(size: 8.5, weight: .semibold))
                            .foregroundStyle(.secondary)
                    }
                    .padding(.horizontal, 6)
                }
                .popover(isPresented: $showToolbarChannelPopover, arrowEdge: .bottom) {
                    ConnectionChannelControlView(model: model, i18n: i18n, embedded: false)
                }
                .help(i18n.t("channel.section.metrics"))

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

    private var mainToolbarPathDotColor: Color {
        guard model.controllerConnected,
              let sel = model.activeConnectionPaths.first(where: { $0.is_selected }) ?? model.activeConnectionPaths.first else {
            return Color.secondary.opacity(0.65)
        }
        if sel.rtt_ms >= 80.0 { return .red }
        if sel.is_relay || sel.rtt_ms >= 35.0 { return .orange }
        return .green
    }

    private var mainToolbarConnectionTitle: String {
        if model.isSwitchingPolicy {
            return i18n.t("channel.switching")
        }
        if model.controllerConnected,
           let sel = model.activeConnectionPaths.first(where: { $0.is_selected }) ?? model.activeConnectionPaths.first {
            let kind = NNConnectionTransportKind.classify(isRelay: sel.is_relay, remoteAddr: sel.remote_addr)
            let rtt = String(format: "%.1fms", sel.rtt_ms)
            if model.activeConnectionPolicy == .auto {
                return "\(i18n.t("path.auto_short")) · \(i18n.transportName(kind)) \(rtt)"
            }
            return "\(i18n.transportName(kind)) \(rtt)"
        }
        return i18n.policyName(model.policy)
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
                        Text("\(NNConnectionTransportKind.classify(isRelay: sess.is_relay, remoteAddr: sess.remote_addr).shortLabel) \(String(format: "%.1fms", sess.rtt_ms)) · ↑ \(formatBitrateBps(sess.tx_bps)) · \(formatDurationSecs(elapsed))")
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
                    showCardChannelPopover.toggle()
                } label: {
                    HStack(spacing: 7) {
                        Circle()
                            .fill(isRelay ? Color.orange : Color.green)
                            .frame(width: 6.5, height: 6.5)
                        Text(model.connectionPathBadge)
                            .font(.system(size: 11.5, weight: .medium))
                            .monospacedDigit()
                            .foregroundStyle(.primary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                        Spacer()
                        HStack(spacing: 3) {
                            Text(i18n.t("channel.btn.switch"))
                                .font(.system(size: 11, weight: .medium))
                            Image(systemName: "chevron.down")
                                .font(.system(size: 8.5, weight: .semibold))
                        }
                        .foregroundStyle(Color.accentColor)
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
                .popover(isPresented: $showCardChannelPopover, arrowEdge: .bottom) {
                    ConnectionChannelControlView(model: model, i18n: i18n, embedded: false)
                }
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

                let curVer = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "0.2.0"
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
                    ConnectionChannelControlView(model: model, i18n: i18n, embedded: true)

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
                            if model.controllerConnected,
                               let sel = model.activeConnectionPaths.first(where: { $0.is_selected }) ?? model.activeConnectionPaths.first {
                                let kind = NNConnectionTransportKind.classify(isRelay: sel.is_relay, remoteAddr: sel.remote_addr)
                                let cleanAddr = NNConnectionTransportKind.cleanRemoteAddr(sel.remote_addr)
                                let prefix = model.activeConnectionPolicy == .auto ? "\(i18n.t("path.auto_short")) · " : ""
                                diagRow(
                                    i18n.t("diag.row.path"),
                                    "\(prefix)\(i18n.transportName(kind)) · \(String(format: "%.1f ms", sel.rtt_ms)) (\(cleanAddr))",
                                    monospaced: false
                                )
                            }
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
                        Text("30").tag(UInt32(30))
                        Text("60").tag(UInt32(60))
                        Text("120").tag(UInt32(120))
                        Text("144").tag(UInt32(144))
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                    .frame(width: 240)
                }
                groupDivider
                HStack {
                    Text(i18n.t("media.bitrate"))
                        .font(.system(size: 13, weight: .medium))
                    Spacer()
                    Picker(i18n.t("media.bitrate"), selection: $model.maxBitrateMbps) {
                        Text(i18n.t("media.bitrate.auto")).tag(UInt32(0))
                        Text("20 Mbps").tag(UInt32(20))
                        Text("50 Mbps").tag(UInt32(50))
                        Text("100 Mbps").tag(UInt32(100))
                        Text("200 Mbps").tag(UInt32(200))
                        Text("500 Mbps").tag(UInt32(500))
                    }
                    .labelsHidden()
                    .frame(width: 190)
                }
                groupDivider
                settingsToggleRow("HDR 10-bit (BT.2020 PQ)", isOn: $model.preferHdr)
                groupDivider
                settingsToggleRow("4:4:4 真彩无损色度", isOn: $model.prefer444)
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

// MARK: - 连接方式切换与通道实时速度 / 延迟 / 最大带宽对比面板

private func formatBandwidthCeiling(_ bps: UInt64) -> String {
    if bps >= 1_000_000_000 {
        return String(format: "%.1f Gbps", Double(bps) / 1_000_000_000.0)
    } else if bps >= 1_000_000 {
        let m = Double(bps) / 1_000_000.0
        return m >= 100 || abs(m - m.rounded()) < 0.05
            ? String(format: "%.0f Mbps", m)
            : String(format: "%.1f Mbps", m)
    } else if bps >= 1_000 {
        return String(format: "%.0f Kbps", Double(bps) / 1_000.0)
    } else {
        return "—"
    }
}

/// 复用于：远端桌面标题栏 Popover、主窗口顶部工具栏 Popover、主窗口已连接状态条 Popover、设置 → 网络页。
struct ConnectionChannelControlView: View {
    @ObservedObject var model: AppModel
    @ObservedObject var i18n: NNI18n
    let embedded: Bool
    @Environment(\.colorScheme) private var colorScheme

    private enum ChannelBucket: Int, CaseIterable, Identifiable {
        case lan
        case tailscale
        case publicP2P
        case relay
        var id: Int { rawValue }
    }

    private struct ChannelRowItem: Identifiable {
        let id: Int
        let title: String
        let statusBadge: String
        let dotColor: Color
        let isActive: Bool
        let isDisabled: Bool
        let isLowBwTrap: Bool
        let speedText: String
        let latencyText: String
        let latencySubtext: String?
        let latencyColor: Color
        let maxBwText: String
        let maxBwMeasured: Bool
        let addrHint: String?
    }

    private var hairlineColor: Color {
        colorScheme == .dark ? Color.white.opacity(0.10) : Color.black.opacity(0.08)
    }

    private var subtleFill: Color {
        colorScheme == .dark ? Color.white.opacity(0.05) : Color.black.opacity(0.035)
    }

    private var visiblePolicies: [NNNetworkPolicy] {
        if embedded {
            return NNNetworkPolicy.allCases
        }
        // 快捷 Popover 优先展示 6 档常用策略（仅当用户已选 Loopback 时一并展示）
        var list: [NNNetworkPolicy] = [.auto, .publicP2P, .lanOnly, .tailnetOnly, .lanAndTailnet, .allowSelfHostedWan]
        if model.policy == .loopbackOnly || model.activeConnectionPolicy == .loopbackOnly {
            list.append(.loopbackOnly)
        }
        return list
    }

    private func isBucketAllowed(_ bucket: ChannelBucket, under pol: NNNetworkPolicy) -> Bool {
        switch pol {
        case .auto: return true
        case .publicP2P: return bucket == .publicP2P || bucket == .relay
        case .lanOnly: return bucket == .lan
        case .tailnetOnly: return bucket == .tailscale
        case .lanAndTailnet: return bucket == .lan || bucket == .tailscale
        case .allowSelfHostedWan: return true
        case .loopbackOnly: return false
        }
    }

    private func matchingSnapshot(for bucket: ChannelBucket) -> (NNPathSnapshot, NNConnectionTransportKind, Bool)? {
        let kinds: [NNConnectionTransportKind]
        switch bucket {
        case .lan: kinds = [.lanDirect]
        case .tailscale: kinds = [.tailscaleDirect]
        case .publicP2P: kinds = [.ipv6Direct, .p2pDirect]
        case .relay: kinds = [.relay]
        }

        // 1. 优先匹配当前活跃会话的 live / probed 路径
        let liveMatches = model.activeConnectionPaths.compactMap { p -> (NNPathSnapshot, NNConnectionTransportKind)? in
            let k = NNConnectionTransportKind.classify(isRelay: p.is_relay, remoteAddr: p.remote_addr)
            return kinds.contains(k) ? (p, k) : nil
        }
        if let selected = liveMatches.first(where: { $0.0.is_selected }) {
            return (selected.0, selected.1, true)
        }
        if let bestLive = liveMatches.min(by: { $0.0.rtt_ms < $1.0.rtt_ms }) {
            return (bestLive.0, bestLive.1, true)
        }

        // 2. 其次匹配同会话历史切换过的实测记录（标注为非当前 live）
        let cachedMatches = kinds.compactMap { k -> (NNPathSnapshot, NNConnectionTransportKind)? in
            guard let snap = model.channelHistoryByKind[k] else { return nil }
            return (snap, k)
        }
        if let bestCached = cachedMatches.min(by: { $0.0.rtt_ms < $1.0.rtt_ms }) {
            return (bestCached.0, bestCached.1, false)
        }
        return nil
    }

    private func matchingProbeResult(for bucket: ChannelBucket) -> NNChannelProbeResult? {
        guard let report = model.channelProbeReport else { return nil }
        switch bucket {
        case .lan:
            return report.channels.first(where: { $0.channel_kind == "lan" || $0.policy_id == NNNetworkPolicy.lanOnly.rawValue })
        case .tailscale:
            return report.channels.first(where: { $0.channel_kind == "tailscale" || $0.policy_id == NNNetworkPolicy.tailnetOnly.rawValue })
        case .publicP2P:
            return report.channels.first(where: { ($0.channel_kind == "ipv6" || $0.channel_kind == "p2p") && !$0.is_relay })
                ?? report.channels.first(where: { $0.policy_id == NNNetworkPolicy.publicP2P.rawValue && !$0.is_relay })
        case .relay:
            return report.channels.first(where: { $0.is_relay || $0.channel_kind == "relay" })
        }
    }

    private var channelRows: [ChannelRowItem] {
        let effectivePolicy = model.controllerConnected ? model.activeConnectionPolicy : model.policy
        return ChannelBucket.allCases.map { bucket in
            let allowed = isBucketAllowed(bucket, under: effectivePolicy)
            let defaultCap: UInt64 = (bucket == .relay) ? 12_000_000 : 500_000_000
            let defaultTitle: String
            switch bucket {
            case .lan: defaultTitle = i18n.t("path.lan")
            case .tailscale: defaultTitle = i18n.t("path.tailscale")
            case .publicP2P: defaultTitle = i18n.t("path.p2p")
            case .relay: defaultTitle = i18n.t("path.relay")
            }
            let probed = matchingProbeResult(for: bucket)

            if let (snap, kind, isLive) = matchingSnapshot(for: bucket) {
                let title = (bucket == .publicP2P && kind == .ipv6Direct) ? i18n.t("path.ipv6") : defaultTitle
                let isSelected = isLive && snap.is_selected
                let isTrap = snap.is_low_bandwidth_trap || (probed?.reachable == true && probed?.is_low_bandwidth_trap == true)
                let badge: String
                let dotColor: Color
                if isSelected {
                    badge = (effectivePolicy == .auto) ? i18n.t("path.auto_selected") : i18n.t("channel.state.active")
                    if isTrap || snap.is_relay || snap.rtt_ms >= 35.0 {
                        dotColor = snap.rtt_ms >= 80.0 ? .red : .orange
                    } else {
                        dotColor = .green
                    }
                } else if !allowed {
                    badge = i18n.t("channel.state.blocked")
                    dotColor = Color.secondary.opacity(0.45)
                } else if isTrap {
                    badge = i18n.t("channel.trap_badge")
                    dotColor = .orange
                } else if isLive && snap.is_probed_candidate {
                    badge = i18n.t("channel.state.probed")
                    dotColor = .blue
                } else if isLive {
                    badge = i18n.t("channel.state.standby")
                    dotColor = .blue
                } else {
                    badge = i18n.t("channel.state.probed")
                    dotColor = Color.secondary.opacity(0.7)
                }

                let liveRx = isSelected ? max(snap.rx_bps, model.latestControllerRxBps) : snap.rx_bps
                let liveTx = isSelected ? max(snap.tx_bps, model.latestControllerTxBps) : snap.tx_bps
                let speedText: String
                if isSelected {
                    if liveRx > 0 {
                        speedText = "↓\(formatBitrateBps(liveRx))"
                    } else if liveTx > 0 {
                        speedText = "↑\(formatBitrateBps(liveTx))"
                    } else {
                        speedText = "0 bps"
                    }
                } else if snap.peak_bps > 0 {
                    speedText = "峰值 \(formatBitrateBps(snap.peak_bps))"
                } else if isLive {
                    speedText = i18n.t("channel.state.standby")
                } else {
                    speedText = "—"
                }

                let rttVal = snap.rtt_ms > 0 ? snap.rtt_ms : (probed?.idle_rtt_ms ?? 0)
                let latencyText = rttVal > 0 ? String(format: "%.1f ms", rttVal) : "—"
                let bloatMs = max(snap.queue_delay_ms, (probed?.loaded_rtt_ms ?? 0) - (probed?.idle_rtt_ms ?? 0))
                let latencySubtext: String? = bloatMs >= 10.0 ? String(format: "+%.0fms", bloatMs) : nil
                let latencyColor: Color
                if !allowed && !isSelected {
                    latencyColor = .secondary
                } else if rttVal <= 0 {
                    latencyColor = .secondary
                } else if rttVal < 25.0 {
                    latencyColor = .green
                } else if rttVal < 70.0 {
                    latencyColor = .primary
                } else if rttVal < 120.0 {
                    latencyColor = .orange
                } else {
                    latencyColor = .red
                }

                // 优先采用真实测速或 Host BBRv3 实测最大带宽；未实测时如实标「上限」
                let measuredBps: UInt64
                if let pBps = probed?.measured_bandwidth_bps, pBps > 0 {
                    measuredBps = min(pBps, probed?.protocol_cap_bps ?? defaultCap)
                } else if snap.bandwidth_measured && snap.max_bandwidth_bps > 0 {
                    measuredBps = snap.max_bandwidth_bps
                } else {
                    measuredBps = 0
                }
                let maxBwMeasured = measuredBps > 0
                let capBps = snap.protocol_cap_bps > 0 ? snap.protocol_cap_bps : defaultCap
                let maxBwText = maxBwMeasured
                    ? "\(i18n.t("channel.bw.measured")) \(formatBandwidthCeiling(measuredBps))"
                    : "\(i18n.t("channel.bw.cap")) \(formatBandwidthCeiling(capBps))"
                let cleanAddr = NNConnectionTransportKind.cleanRemoteAddr(snap.remote_addr)

                return ChannelRowItem(
                    id: bucket.rawValue,
                    title: title,
                    statusBadge: badge,
                    dotColor: dotColor,
                    isActive: isSelected,
                    isDisabled: !allowed && !isSelected,
                    isLowBwTrap: isTrap,
                    speedText: speedText,
                    latencyText: latencyText,
                    latencySubtext: latencySubtext,
                    latencyColor: latencyColor,
                    maxBwText: maxBwText,
                    maxBwMeasured: maxBwMeasured,
                    addrHint: cleanAddr
                )
            } else if let p = probed {
                let title = (bucket == .publicP2P && p.channel_kind == "ipv6") ? i18n.t("path.ipv6") : defaultTitle
                if p.reachable {
                    let isTrap = p.is_low_bandwidth_trap
                    let bloatMs = p.loaded_rtt_ms - p.idle_rtt_ms
                    let measured = p.measured_bandwidth_bps > 0
                    let cap = p.protocol_cap_bps > 0 ? p.protocol_cap_bps : defaultCap
                    let bwText = measured
                        ? "\(i18n.t("channel.bw.measured")) \(formatBandwidthCeiling(min(p.measured_bandwidth_bps, cap)))"
                        : "\(i18n.t("channel.bw.cap")) \(formatBandwidthCeiling(cap))"
                    return ChannelRowItem(
                        id: bucket.rawValue,
                        title: title,
                        statusBadge: isTrap ? i18n.t("channel.trap_badge") : (allowed ? i18n.t("channel.state.probed") : i18n.t("channel.state.blocked")),
                        dotColor: isTrap ? .orange : (allowed ? .blue : Color.secondary.opacity(0.45)),
                        isActive: false,
                        isDisabled: !allowed,
                        isLowBwTrap: isTrap,
                        speedText: allowed ? i18n.t("channel.state.standby") : "—",
                        latencyText: p.idle_rtt_ms > 0 ? String(format: "%.1f ms", p.idle_rtt_ms) : "—",
                        latencySubtext: bloatMs >= 10.0 ? String(format: "+%.0fms", bloatMs) : nil,
                        latencyColor: p.idle_rtt_ms < 25.0 ? .green : (p.idle_rtt_ms < 70.0 ? .primary : .orange),
                        maxBwText: bwText,
                        maxBwMeasured: measured,
                        addrHint: NNConnectionTransportKind.cleanRemoteAddr(p.remote_addr)
                    )
                } else {
                    return ChannelRowItem(
                        id: bucket.rawValue,
                        title: title,
                        statusBadge: allowed ? i18n.t("channel.unreachable") : i18n.t("channel.state.blocked"),
                        dotColor: Color.secondary.opacity(0.35),
                        isActive: false,
                        isDisabled: true,
                        isLowBwTrap: false,
                        speedText: "—",
                        latencyText: "—",
                        latencySubtext: nil,
                        latencyColor: .secondary,
                        maxBwText: "—",
                        maxBwMeasured: false,
                        addrHint: p.note.isEmpty ? nil : p.note
                    )
                }
            } else {
                return ChannelRowItem(
                    id: bucket.rawValue,
                    title: defaultTitle,
                    statusBadge: allowed ? i18n.t("channel.state.idle") : i18n.t("channel.state.blocked"),
                    dotColor: Color.secondary.opacity(allowed ? 0.55 : 0.30),
                    isActive: false,
                    isDisabled: !allowed,
                    isLowBwTrap: false,
                    speedText: "—",
                    latencyText: "—",
                    latencySubtext: nil,
                    latencyColor: .secondary,
                    maxBwText: allowed ? "\(i18n.t("channel.bw.cap")) \(formatBandwidthCeiling(defaultCap))" : "—",
                    maxBwMeasured: false,
                    addrHint: nil
                )
            }
        }
    }

    private var autoLandingSubtitle: String? {
        guard model.controllerConnected,
              model.activeConnectionPolicy == .auto,
              let sel = model.activeConnectionPaths.first(where: { $0.is_selected }) ?? model.activeConnectionPaths.first else {
            return nil
        }
        let kind = NNConnectionTransportKind.classify(isRelay: sel.is_relay, remoteAddr: sel.remote_addr)
        let addr = NNConnectionTransportKind.cleanRemoteAddr(sel.remote_addr)
        return "\(i18n.t("path.auto_selected"))：\(i18n.transportName(kind)) · \(String(format: "%.1f ms", sel.rtt_ms)) · \(addr)"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            // Section 1: 各通道实时速度 / 延迟 / 最大带宽对比表 + 一键主动测速
            HStack(spacing: 8) {
                Text(i18n.t("channel.section.metrics"))
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(.secondary)
                Spacer()
                if model.isSwitchingPolicy {
                    HStack(spacing: 5) {
                        ProgressView().controlSize(.mini)
                        Text(i18n.t("channel.switching"))
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                    }
                } else {
                    Button {
                        model.probeAllChannels(autoSwitchIfInAutoMode: true)
                    } label: {
                        HStack(spacing: 4) {
                            if model.isProbingChannels {
                                ProgressView().controlSize(.mini)
                            } else {
                                Image(systemName: "speedometer")
                                    .font(.system(size: 10.5, weight: .medium))
                            }
                            Text(model.isProbingChannels ? i18n.t("channel.probing") : i18n.t("channel.probe_btn"))
                                .font(.system(size: 11, weight: .medium))
                        }
                        .padding(.horizontal, 7.5)
                        .padding(.vertical, 3)
                        .background(Color.accentColor.opacity(colorScheme == .dark ? 0.18 : 0.11), in: Capsule())
                        .foregroundStyle(Color.accentColor)
                    }
                    .buttonStyle(.plain)
                    .disabled(model.isProbingChannels || (model.activePersistedHostId == nil && model.knownHosts.isEmpty))
                }
            }

            VStack(spacing: 0) {
                // 表头
                HStack(spacing: 6) {
                    Text(i18n.t("channel.col.name"))
                        .frame(maxWidth: .infinity, alignment: .leading)
                    Text(i18n.t("channel.col.speed"))
                        .frame(width: 78, alignment: .trailing)
                    Text(i18n.t("channel.col.latency"))
                        .frame(width: 60, alignment: .trailing)
                    Text(i18n.t("channel.col.max_bw"))
                        .frame(width: 92, alignment: .trailing)
                }
                .font(.system(size: 10.5, weight: .semibold))
                .foregroundStyle(.secondary)
                .padding(.horizontal, 9)
                .padding(.vertical, 5.5)

                Rectangle().fill(hairlineColor).frame(height: 0.5)

                ForEach(Array(channelRows.enumerated()), id: \.element.id) { idx, row in
                    channelRowView(row)
                    if idx < channelRows.count - 1 {
                        Rectangle().fill(hairlineColor).frame(height: 0.5).padding(.leading, 9)
                    }
                }
            }
            .background(subtleFill, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .strokeBorder(hairlineColor, lineWidth: 0.5)
            )

            if let report = model.channelProbeReport, !report.recommendation_reason.isEmpty {
                HStack(spacing: 6) {
                    Image(systemName: "checkmark.seal.fill")
                        .font(.system(size: 11))
                        .foregroundStyle(.green)
                    Text(report.recommendation_reason)
                        .font(.system(size: 11))
                        .foregroundStyle(.primary.opacity(0.9))
                        .lineLimit(2)
                    Spacer(minLength: 4)
                    if let recRaw = report.recommended_policy_id,
                       let recPol = NNNetworkPolicy(rawValue: recRaw),
                       model.controllerConnected,
                       model.activeConnectionPolicy != recPol,
                       model.autoPinnedTransportPolicy != recPol {
                        Button(i18n.t("channel.apply_best")) {
                            model.switchConnectionPolicy(recPol)
                        }
                        .font(.system(size: 10.5, weight: .semibold))
                        .buttonStyle(.plain)
                        .foregroundStyle(Color.accentColor)
                    }
                }
                .padding(.horizontal, 8.5)
                .padding(.vertical, 5.5)
                .background(Color.green.opacity(colorScheme == .dark ? 0.13 : 0.08), in: RoundedRectangle(cornerRadius: 7, style: .continuous))
            } else if !model.controllerConnected {
                Text(i18n.t("channel.idle_hint"))
                    .font(.system(size: 10.5))
                    .foregroundStyle(.secondary)
            }

            if let err = model.policySwitchError {
                HStack(spacing: 6) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 11))
                        .foregroundStyle(.orange)
                    Text(err)
                        .font(.system(size: 11))
                        .foregroundStyle(.primary)
                        .lineLimit(2)
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 5.5)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Color.orange.opacity(colorScheme == .dark ? 0.16 : 0.11), in: RoundedRectangle(cornerRadius: 7, style: .continuous))
            }

            // Section 2: 交互式连接方式切换列表
            Text(i18n.t("channel.section.switch"))
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(.secondary)
                .padding(.top, 2)

            VStack(spacing: 2) {
                ForEach(visiblePolicies) { pol in
                    let isSelected = (model.controllerConnected ? model.activeConnectionPolicy : model.policy) == pol
                    let isThisSwitching = model.isSwitchingPolicy && model.switchingTargetPolicy == pol
                    Button {
                        model.switchConnectionPolicy(pol)
                    } label: {
                        HStack(alignment: .center, spacing: 8) {
                            ZStack {
                                if isThisSwitching {
                                    ProgressView().controlSize(.mini)
                                } else if isSelected {
                                    Image(systemName: "checkmark.circle.fill")
                                        .font(.system(size: 13))
                                        .foregroundStyle(Color.accentColor)
                                } else {
                                    Image(systemName: "circle")
                                        .font(.system(size: 13))
                                        .foregroundStyle(.tertiary)
                                }
                            }
                            .frame(width: 16, height: 16)

                            VStack(alignment: .leading, spacing: 1.5) {
                                Text(i18n.policyName(pol))
                                    .font(.system(size: 12, weight: isSelected ? .semibold : .medium))
                                    .foregroundStyle(.primary)
                                    .lineLimit(1)
                                if pol == .auto, let landed = autoLandingSubtitle {
                                    Text(landed)
                                        .font(.system(size: 10.5, weight: .medium))
                                        .foregroundStyle(Color.green)
                                        .lineLimit(1)
                                        .truncationMode(.middle)
                                } else {
                                    Text(i18n.policyDesc(pol))
                                        .font(.system(size: 10.5))
                                        .foregroundStyle(.secondary)
                                        .lineLimit(embedded ? 2 : 1)
                                }
                            }
                            Spacer(minLength: 4)
                        }
                        .padding(.horizontal, 8)
                        .padding(.vertical, 6)
                        .contentShape(Rectangle())
                        .background(
                            isSelected
                                ? Color.accentColor.opacity(colorScheme == .dark ? 0.16 : 0.10)
                                : Color.clear,
                            in: RoundedRectangle(cornerRadius: 7, style: .continuous)
                        )
                    }
                    .buttonStyle(.plain)
                    .disabled(model.isSwitchingPolicy)
                }
            }
        }
        .padding(embedded ? 0 : 12)
        .frame(width: embedded ? nil : 484)
    }

    @ViewBuilder
    private func channelRowView(_ row: ChannelRowItem) -> some View {
        let badgeFg: Color = row.isLowBwTrap ? .orange : (row.isActive ? .accentColor : .secondary)
        let badgeBg: Color = badgeFg.opacity(row.isActive || row.isLowBwTrap ? 0.15 : 0.10)
        let maxBwFg: Color = row.isLowBwTrap
            ? .orange
            : (row.maxBwMeasured ? .primary : (row.isDisabled ? .secondary.opacity(0.6) : .secondary))
        let rowBg: Color = row.isActive
            ? Color.accentColor.opacity(colorScheme == .dark ? 0.11 : 0.07)
            : .clear

        HStack(spacing: 6) {
            HStack(spacing: 6) {
                Circle()
                    .fill(row.dotColor)
                    .frame(width: 6.5, height: 6.5)
                VStack(alignment: .leading, spacing: 1) {
                    HStack(spacing: 4) {
                        Text(row.title)
                            .font(.system(size: 11.5, weight: row.isActive ? .semibold : .medium))
                            .foregroundStyle(row.isDisabled ? Color.secondary : Color.primary)
                            .lineLimit(1)
                        Text(row.statusBadge)
                            .font(.system(size: 9.5, weight: .medium))
                            .foregroundStyle(badgeFg)
                            .padding(.horizontal, 4.5)
                            .padding(.vertical, 1)
                            .background(badgeBg, in: Capsule())
                    }
                    if let addr = row.addrHint, !addr.isEmpty {
                        Text(addr)
                            .font(.system(size: 9.5, design: .monospaced))
                            .foregroundStyle(.tertiary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                    }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)

            Text(row.speedText)
                .font(.system(size: 11, weight: row.isActive ? .semibold : .regular, design: .monospaced))
                .monospacedDigit()
                .foregroundStyle(row.isActive ? Color.primary : Color.secondary)
                .frame(width: 78, alignment: .trailing)
                .lineLimit(1)

            VStack(alignment: .trailing, spacing: 0.5) {
                Text(row.latencyText)
                    .font(.system(size: 11, weight: .medium, design: .monospaced))
                    .monospacedDigit()
                    .foregroundStyle(row.latencyColor)
                    .lineLimit(1)
                if let sub = row.latencySubtext {
                    Text(sub)
                        .font(.system(size: 9, design: .monospaced))
                        .foregroundStyle(Color.orange)
                        .lineLimit(1)
                }
            }
            .frame(width: 60, alignment: .trailing)

            Text(row.maxBwText)
                .font(.system(size: 10.5, weight: row.maxBwMeasured ? .semibold : .regular, design: .monospaced))
                .monospacedDigit()
                .foregroundStyle(maxBwFg)
                .frame(width: 92, alignment: .trailing)
                .lineLimit(1)
        }
        .padding(.horizontal, 9)
        .padding(.vertical, 6)
        .background(rowBg)
    }
}
