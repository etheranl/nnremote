import SwiftUI
import UIKit
#if canImport(NNRemoteIOSCore)
import NNRemoteIOSCore
#endif

@MainActor
public final class IOSAppModel: ObservableObject {
    @Published public var policy: NNIOSNetworkPolicy = .publicP2P {
        didSet { UserDefaults.standard.set(Int(policy.rawValue), forKey: "nn.network") }
    }
    @Published public var relayUrl = "" {
        didSet { UserDefaults.standard.set(relayUrl, forKey: "nn.relay") }
    }
    @Published public var ticketInput: String = ""
    @Published public var clipboardSyncEnabled = true {
        didSet { UserDefaults.standard.set(clipboardSyncEnabled, forKey: "nn.clipboard") }
    }
    @Published public var trackpadMode = false {
        didSet { UserDefaults.standard.set(trackpadMode, forKey: "nn.trackpad") }
    }
    @Published var fps = 60 { didSet { saveDisplayPreferences() } }
    @Published var bitrate = 0 { didSet { saveDisplayPreferences() } }
    @Published var showCursor = false { didSet { saveDisplayPreferences() } }
    @Published private(set) var connecting = false
    @Published var alertKey: String?
    @Published private(set) var loadingWindows = false
    private var attempt = UUID()
    private let displayQueue = DispatchQueue(label: "dev.nnremote.ios.display", qos: .userInitiated)

    @Published public var connected: Bool = false
    @Published public var pathBadge: String = ""
    @Published public var statusText: String = ""
    @Published public var languagePref: NNIOSLanguagePref = .auto {
        didSet {
            i18n.pref = languagePref
        }
    }
    @Published public var knownHosts: [NNIOSKnownHost] = []
    @Published public var remoteWindows: [NNIOSRemoteWindow] = []
    @Published public var remoteDisplayScale: NNIOSDisplayScaleInfo?
    @Published public var remoteDisplayModes: NNIOSDisplayModesInfo?
    @Published public var activeTargetTitle: String = ""
    @Published public var activeMods: Set<UInt32> = []

    public let i18n = NNIOSI18n()

    @Published public var showScanner: Bool = false
    @Published public var showWindowPicker: Bool = false
    @Published public var showClipboardSheet: Bool = false
    @Published public var clipboardDraft: String = ""

    public let canvas = IOSMetalCanvasView(frame: .zero)
    private let runtime = NNIOSRuntime()
    private var bridge: NNIOSControllerBridge?
    private var decoder: IOSVideoDecoder?
    private let clipboard = IOSClipboardSync()
    private var telemetryTimer: Timer?
    private var activeWindowEpoch: UInt64 = 0
    @Published private(set) var videoAspect: CGFloat?
    @Published private(set) var switchingTarget = false
    private var readingTelemetry = false

    public init() {
        self.languagePref = i18n.pref
        self.pathBadge = i18n.t("status.disconnected")
        let defaults = UserDefaults.standard
        self.policy = NNIOSNetworkPolicy(rawValue: UInt8(clamping: defaults.integer(forKey: "nn.network"))) ?? .publicP2P
        self.relayUrl = defaults.string(forKey: "nn.relay") ?? ""
        self.clipboardSyncEnabled = defaults.object(forKey: "nn.clipboard") as? Bool ?? true
        self.trackpadMode = defaults.bool(forKey: "nn.trackpad")
        self.fps = [30, 60, 120].first { $0 == defaults.integer(forKey: "nn.fps") } ?? 60
        self.bitrate = [0, 10, 20, 35, 50].first { $0 == defaults.integer(forKey: "nn.bitrate") } ?? 0
        self.showCursor = defaults.bool(forKey: "nn.cursor")
        self.activeTargetTitle = i18n.t("target.fullscreen")
        refreshKnownHosts()
        canvas.onInputEvent = { [weak self] ev in
            guard let self, self.activeWindowEpoch != 0, ev.windowEpoch == self.activeWindowEpoch else { return }
            self.bridge?.sendInput(ev)
        }
        canvas.onVideoSizeChange = { [weak self] size in
            guard let self, self.connected else { return }
            self.videoAspect = size.width / size.height
        }
    }

    private func dataDir() -> String {
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first!
        return base.appendingPathComponent("NNRemote/controller", isDirectory: true).path
    }

    public func refreshKnownHosts() {
        knownHosts = NNIOSRuntime.loadKnownHosts(dataDir: dataDir())
    }

    private func saveDisplayPreferences() {
        let defaults = UserDefaults.standard
        defaults.set(fps, forKey: "nn.fps")
        defaults.set(bitrate, forKey: "nn.bitrate")
        defaults.set(showCursor, forKey: "nn.cursor")
        updateDisplayPreferences()
    }

    private func updateDisplayPreferences() {
        guard let bridge else { return }
        let settings = (UInt32(fps), UInt32(bitrate), showCursor)
        displayQueue.async {
            bridge.setStreamPreferences(maxFps: settings.0, maxBitrateMbps: settings.1, showRemoteCursor: settings.2)
        }
    }

    public func connectWithTicket() {
        let code = ticketInput.trimmingCharacters(in: .whitespacesAndNewlines)
        guard code.contains("nnr1:") else {
            alertKey = "status.invalid"
            return
        }
        connect(ticket: code, hostID: nil)
    }

    public func connectPersisted(_ host: NNIOSKnownHost) {
        connect(ticket: nil, hostID: host.host_id)
    }

    private func connect(ticket: String?, hostID: String?) {
        guard !connecting, !connected else { return }
        guard let runtime else { alertKey = "status.runtime"; return }
        let token = UUID()
        attempt = token
        connecting = true
        alertKey = nil
        let directory = dataDir()
        let network = policy
        let relay = network == .allowSelfHostedWan ? relayUrl.trimmingCharacters(in: .whitespacesAndNewlines) : ""
        let name = UIDevice.current.name
        let video = IOSVideoDecoder(
            onDecoded: { [weak canvas] pb, _ in canvas?.submitPixelBuffer(pb) },
            onNeedsKeyFrame: { [weak self] in
                DispatchQueue.main.async {
                    guard let self, self.attempt == token, self.activeWindowEpoch != 0 else { return }
                    self.bridge?.requestKeyFrame(windowEpoch: self.activeWindowEpoch)
                }
            }
        )
        decoder = video
        let onFrame: (NNIOSVideoFrame) -> Void = { [weak video] frame in
            video?.decode(annexB: frame.data, codec: frame.codec, ptsUs: frame.ptsUs)
        }
        let onText: (String) -> Void = { [weak self] text in
            DispatchQueue.main.async {
                guard let self, self.attempt == token, self.connected, self.clipboardSyncEnabled else { return }
                self.clipboardDraft = text
                self.clipboard.applyRemoteText(text)
            }
        }
        // The handshake and initial lease may wait for the network. Keep Cancel responsive.
        let cleanup = displayQueue
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result: NNIOSControllerBridge?
            if let hostID {
                result = NNIOSControllerBridge(runtime: runtime, dataDir: directory, policy: network,
                    relayUrl: relay, persistedHostId: hostID, clientLabel: name, supportHevc8Bit: true,
                    onVideoFrame: onFrame, onClipboardText: onText)
            } else {
                result = NNIOSControllerBridge(runtime: runtime, dataDir: directory, policy: network,
                    relayUrl: relay, ticket: ticket ?? "", clientLabel: name, supportHevc8Bit: true,
                    onVideoFrame: onFrame, onClipboardText: onText)
            }
            _ = result?.acquireInputLease(ttlMs: 30_000)
            DispatchQueue.main.async { [weak self, runtime] in
                defer { withExtendedLifetime(runtime) {} }
                guard let self, self.attempt == token else {
                    cleanup.async {
                        result?.disconnect()
                        withExtendedLifetime(runtime) {}
                    }
                    return
                }
                self.connecting = false
                guard let result else {
                    self.decoder = nil
                    self.alertKey = hostID == nil ? "status.connect_failed" : "status.reconnect_failed"
                    return
                }
                self.ticketInput = ""
                self.attachConnectedBridge(result)
                self.refreshKnownHosts()
            }
        }
    }

    public func refreshWindows() {
        guard let bridge, !loadingWindows else { return }
        loadingWindows = true
        displayQueue.async { [weak self] in
            let windows = bridge.listWindows()
            DispatchQueue.main.async {
                guard let self, self.bridge === bridge else { return }
                self.remoteWindows = windows
                self.loadingWindows = false
            }
        }
    }

    private func attachConnectedBridge(_ b: NNIOSControllerBridge) {
        bridge = b
        connected = true
        pathBadge = i18n.t("status.connected")
        subscribeFullDisplay()
        updateDisplayPreferences()
        refreshWindows()
        refreshRemoteDisplayScale()

        if clipboardSyncEnabled {
            clipboard.start { [weak b] text in
                b?.sendClipboardText(text)
            }
        }
        telemetryTimer?.invalidate()
        telemetryTimer = Timer.scheduledTimer(withTimeInterval: 2.0, repeats: true) { [weak self] _ in
            Task { @MainActor in
                self?.updateTelemetry()
            }
        }
    }

    private func updateTelemetry() {
        guard let bridge, !readingTelemetry else { return }
        readingTelemetry = true
        displayQueue.async { [weak self] in
            let paths = bridge.paths()
            let selected = paths.first(where: { $0.is_selected }) ?? paths.first
            _ = bridge.acquireInputLease(ttlMs: 30_000)
            DispatchQueue.main.async {
                guard let self, self.bridge === bridge else { return }
                self.readingTelemetry = false
                if let selected {
                    let kind = selected.is_relay ? "Relay" : "P2P"
                    self.pathBadge = "\(kind) · \(String(format: "%.1f", selected.rtt_ms)) ms"
                }
            }
        }
    }

    public func subscribeFullDisplay() {
        switchTarget(nil)
    }

    public func subscribeWindow(_ win: NNIOSRemoteWindow) {
        switchTarget(win)
    }

    private func switchTarget(_ window: NNIOSRemoteWindow?) {
        guard let bridge, !switchingTarget else { return }
        releaseModifiers()
        let previous = activeWindowEpoch
        activeWindowEpoch = 0
        switchingTarget = true
        alertKey = nil
        videoAspect = nil
        canvas.resetFrame()
        let windowId = window?.window_id
        activeTargetTitle = window?.title ?? i18n.t("target.fullscreen")
        displayQueue.async { [weak self] in
            if previous != 0 { bridge.unsubscribe(windowEpoch: previous) }
            let subscription = bridge.subscribe(isDisplay: windowId == nil, targetId: windowId ?? 0)
            DispatchQueue.main.async {
                guard let self, self.bridge === bridge else { return }
                self.switchingTarget = false
                guard let subscription else { self.alertKey = "status.no_video"; return }
                self.activeWindowEpoch = subscription.windowEpoch
                self.canvas.windowEpoch = subscription.windowEpoch
                self.canvas.geometryEpoch = subscription.geometryEpoch
                self.statusText = self.activeTargetTitle
            }
        }
    }

    public func tapVirtualKey(hid: UInt32) {
        guard activeWindowEpoch != 0 else { return }
        canvas.sendKey(hid: hid, down: true)
        canvas.sendKey(hid: hid, down: false)
    }

    public func toggleModifier(hid: UInt32) {
        guard activeWindowEpoch != 0 else { return }
        let down = !activeMods.contains(hid)
        if down { activeMods.insert(hid) } else { activeMods.remove(hid) }
        canvas.sendKey(hid: hid, down: down)
    }

    public func sendClipboardDraft() {
        bridge?.sendClipboardText(clipboardDraft)
    }

    public func refreshRemoteDisplayScale(displayIndex: UInt32 = 0) {
        guard let b = bridge else {
            remoteDisplayScale = nil
            remoteDisplayModes = nil
            return
        }
        displayQueue.async { [weak self, weak b] in
            let info = b?.getDisplayScale(displayIndex: displayIndex)
            let modes = b?.getDisplayModes(displayIndex: displayIndex)
            DispatchQueue.main.async {
                guard let self, self.bridge === b else { return }
                self.remoteDisplayScale = (info?.supported == true) ? info : nil
                self.remoteDisplayModes = (modes?.supported == true) ? modes : nil
            }
        }
    }

    public func applyRemoteDisplayMode(width: UInt32, height: UInt32, refreshHz: UInt32 = 60) {
        guard let b = bridge else { return }
        let idx = remoteDisplayModes?.display_index ?? 0
        displayQueue.async { [weak self, weak b] in
            let updated = b?.setDisplayMode(displayIndex: idx, width: width, height: height, refreshHz: refreshHz, restoreOnDisconnect: true)
            let scale = b?.getDisplayScale(displayIndex: idx)
            DispatchQueue.main.async {
                guard let self, self.bridge === b else { return }
                if let updated, updated.supported {
                    self.remoteDisplayModes = updated
                    if let scale, scale.supported { self.remoteDisplayScale = scale }
                    if self.activeWindowEpoch != 0 {
                        b?.requestKeyFrame(windowEpoch: self.activeWindowEpoch)
                    }
                } else {
                    self.refreshRemoteDisplayScale(displayIndex: idx)
                }
            }
        }
    }

    public func matchThisDeviceResolution() {
        let bounds = UIScreen.main.nativeBounds
        let w = UInt32(max(bounds.width, bounds.height))
        let h = UInt32(min(bounds.width, bounds.height))
        applyRemoteDisplayMode(width: w, height: h, refreshHz: 60)
    }

    public func applyRemoteDisplayScale(_ scalePct: UInt32) {
        guard let b = bridge else { return }
        let idx = remoteDisplayScale?.display_index ?? 0
        displayQueue.async { [weak self, weak b] in
            let updated = b?.setDisplayScale(displayIndex: idx, scalePct: scalePct)
            DispatchQueue.main.async {
                guard let self, self.bridge === b else { return }
                if let updated, updated.supported {
                    self.remoteDisplayScale = updated
                    if self.activeWindowEpoch != 0 {
                        b?.requestKeyFrame(windowEpoch: self.activeWindowEpoch)
                    }
                } else {
                    self.refreshRemoteDisplayScale(displayIndex: idx)
                }
            }
        }
    }

    func releaseModifiers() {
        for key in Array(activeMods) { toggleModifier(hid: key) }
        activeMods.removeAll()
    }

    public func disconnect() {
        attempt = UUID()
        connecting = false
        alertKey = nil
        releaseModifiers()
        showWindowPicker = false
        showClipboardSheet = false
        loadingWindows = false
        clipboardDraft = ""
        _ = canvas.endEditing(true)
        telemetryTimer?.invalidate()
        telemetryTimer = nil
        clipboard.stop()
        let previous = activeWindowEpoch
        activeWindowEpoch = 0
        switchingTarget = false
        readingTelemetry = false
        decoder?.invalidate()
        decoder = nil
        canvas.resetFrame()
        videoAspect = nil
        // Close the native handle after outstanding display queries finish.
        if let closing = bridge {
            displayQueue.async { [runtime] in
                if previous != 0 { closing.unsubscribe(windowEpoch: previous) }
                closing.disconnect()
                withExtendedLifetime(runtime) {}
            }
        }
        bridge = nil
        connected = false
        activeMods.removeAll()
        pathBadge = i18n.t("status.disconnected")
        remoteWindows = []
        remoteDisplayScale = nil
        remoteDisplayModes = nil
    }
}
