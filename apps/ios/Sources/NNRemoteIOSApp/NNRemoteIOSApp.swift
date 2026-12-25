import SwiftUI
import UIKit
import CNNCore
import NNRemoteIOSCore

@MainActor
public final class IOSAppModel: ObservableObject {
    @Published public var policy: NNIOSNetworkPolicy = .publicP2P
    @Published public var relayUrl: String = ""
    @Published public var ticketInput: String = ""
    @Published public var clipboardSyncEnabled: Bool = true
    @Published public var trackpadMode: Bool = false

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
    private var inputSeq: UInt64 = 0

    public init() {
        self.languagePref = i18n.pref
        self.pathBadge = i18n.t("status.disconnected")
        self.statusText = i18n.t("status.ready")
        self.activeTargetTitle = i18n.t("target.fullscreen")
        refreshKnownHosts()
        canvas.onInputEvent = { [weak self] ev in
            self?.bridge?.sendInput(ev)
        }
    }

    private func dataDir() -> String {
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first!
        return base.appendingPathComponent("NNRemote/controller", isDirectory: true).path
    }

    public func refreshKnownHosts() {
        knownHosts = NNIOSRuntime.loadKnownHosts(dataDir: dataDir())
    }

    public func connectWithTicket() {
        guard let runtime else {
            statusText = "Rust 核心运行时初始化失败"
            return
        }
        disconnect()
        let cleaned = ticketInput.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleaned.isEmpty else { return }

        guard let b = NNIOSControllerBridge(
            runtime: runtime,
            dataDir: dataDir(),
            policy: policy,
            relayUrl: relayUrl.isEmpty ? nil : relayUrl,
            ticket: cleaned,
            clientLabel: UIDevice.current.name,
            supportHevc8Bit: true,
            onVideoFrame: { [weak self] frame in
                self?.decoder?.decode(annexB: frame.data, codec: frame.codec, ptsUs: frame.ptsUs)
            },
            onClipboardText: { [weak self] text in
                DispatchQueue.main.async {
                    guard let self, self.clipboardSyncEnabled else { return }
                    self.clipboardDraft = text
                    self.clipboard.applyRemoteText(text)
                }
            }
        ) else {
            statusText = i18n.t("status.connect_failed")
            return
        }
        attachConnectedBridge(b)
        refreshKnownHosts()
    }

    public func connectPersisted(_ host: NNIOSKnownHost) {
        guard let runtime else { return }
        disconnect()
        guard let b = NNIOSControllerBridge(
            runtime: runtime,
            dataDir: dataDir(),
            policy: policy,
            relayUrl: relayUrl.isEmpty ? nil : relayUrl,
            persistedHostId: host.host_id,
            clientLabel: UIDevice.current.name,
            supportHevc8Bit: true,
            onVideoFrame: { [weak self] frame in
                self?.decoder?.decode(annexB: frame.data, codec: frame.codec, ptsUs: frame.ptsUs)
            },
            onClipboardText: { [weak self] text in
                DispatchQueue.main.async {
                    guard let self, self.clipboardSyncEnabled else { return }
                    self.clipboardDraft = text
                    self.clipboard.applyRemoteText(text)
                }
            }
        ) else {
            statusText = i18n.t("status.reconnect_failed")
            return
        }
        attachConnectedBridge(b)
    }

    private func attachConnectedBridge(_ b: NNIOSControllerBridge) {
        bridge = b
        connected = true
        _ = b.acquireInputLease(ttlMs: 30_000)
        remoteWindows = b.listWindows()

        decoder = IOSVideoDecoder(
            onDecoded: { [weak self] pb, _ in
                self?.canvas.submitPixelBuffer(pb)
            },
            onNeedsKeyFrame: { [weak self] in
                guard let self, self.activeWindowEpoch != 0 else { return }
                self.bridge?.requestKeyFrame(windowEpoch: self.activeWindowEpoch)
            }
        )

        subscribeFullDisplay()
        updateTelemetry()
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
        guard let b = bridge else { return }
        let paths = b.paths()
        if let sel = paths.first(where: { $0.is_selected }) ?? paths.first {
            let kind = sel.is_relay ? "Relay" : "P2P"
            pathBadge = "\(kind) · \(String(format: "%.1f", sel.rtt_ms))ms"
        }
        _ = b.acquireInputLease(ttlMs: 30_000)
    }

    public func subscribeFullDisplay() {
        guard let b = bridge else { return }
        if activeWindowEpoch != 0 { b.unsubscribe(windowEpoch: activeWindowEpoch) }
        if let sub = b.subscribe(isDisplay: true, targetId: 0) {
            activeWindowEpoch = sub.windowEpoch
            canvas.windowEpoch = sub.windowEpoch
            canvas.geometryEpoch = sub.geometryEpoch
            activeTargetTitle = i18n.t("target.fullscreen")
            statusText = i18n.t("target.fullscreen")
        }
    }

    public func subscribeWindow(_ win: NNIOSRemoteWindow) {
        guard let b = bridge else { return }
        if activeWindowEpoch != 0 { b.unsubscribe(windowEpoch: activeWindowEpoch) }
        if let sub = b.subscribe(isDisplay: false, targetId: win.window_id) {
            activeWindowEpoch = sub.windowEpoch
            canvas.windowEpoch = sub.windowEpoch
            canvas.geometryEpoch = sub.geometryEpoch
            activeTargetTitle = win.title
            statusText = win.title
        }
    }

    public func tapVirtualKey(hid: UInt32) {
        guard let b = bridge, activeWindowEpoch != 0 else { return }
        inputSeq += 1
        b.sendInput(NNIOSInputEvent(windowEpoch: activeWindowEpoch, inputSeq: inputSeq, actionKind: UInt8(NN_INPUT_KEY_DOWN), scancode: hid))
        inputSeq += 1
        b.sendInput(NNIOSInputEvent(windowEpoch: activeWindowEpoch, inputSeq: inputSeq, actionKind: UInt8(NN_INPUT_KEY_UP), scancode: hid))
    }

    public func toggleModifier(hid: UInt32) {
        guard let b = bridge, activeWindowEpoch != 0 else { return }
        inputSeq += 1
        if activeMods.contains(hid) {
            activeMods.remove(hid)
            b.sendInput(NNIOSInputEvent(windowEpoch: activeWindowEpoch, inputSeq: inputSeq, actionKind: UInt8(NN_INPUT_KEY_UP), scancode: hid))
        } else {
            activeMods.insert(hid)
            b.sendInput(NNIOSInputEvent(windowEpoch: activeWindowEpoch, inputSeq: inputSeq, actionKind: UInt8(NN_INPUT_KEY_DOWN), scancode: hid))
        }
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
        DispatchQueue.global(qos: .userInitiated).async { [weak self, weak b] in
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
        DispatchQueue.global(qos: .userInitiated).async { [weak self, weak b] in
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
        DispatchQueue.global(qos: .userInitiated).async { [weak self, weak b] in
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

    public func disconnect() {
        telemetryTimer?.invalidate()
        telemetryTimer = nil
        clipboard.stop()
        if activeWindowEpoch != 0 {
            bridge?.unsubscribe(windowEpoch: activeWindowEpoch)
            activeWindowEpoch = 0
        }
        decoder?.invalidate()
        decoder = nil
        bridge?.disconnect()
        bridge = nil
        connected = false
        activeMods.removeAll()
        pathBadge = i18n.t("status.disconnected")
        remoteWindows = []
        remoteDisplayScale = nil
        remoteDisplayModes = nil
    }
}

public struct NNRemoteIOSRootView: View {
    @StateObject private var model = IOSAppModel()

    private var i18n: NNIOSI18n { model.i18n }

    public init() {}

    public var body: some View {
        ZStack {
            Color(red: 0.04, green: 0.06, blue: 0.13).ignoresSafeArea()
            if model.connected {
                remoteStageView
            } else {
                connectLandingView
            }
        }
        .preferredColorScheme(.dark)
        .sheet(isPresented: $model.showScanner) {
            QRCodeScannerView(
                onScanned: { code in
                    model.ticketInput = code
                    model.showScanner = false
                    model.connectWithTicket()
                },
                onCancel: { model.showScanner = false }
            )
        }
        .sheet(isPresented: $model.showWindowPicker) {
            NavigationStack {
                List {
                    Button(i18n.t("target.fullscreen_primary")) {
                        model.subscribeFullDisplay()
                        model.showWindowPicker = false
                    }
                    ForEach(model.remoteWindows) { win in
                        Button {
                            model.subscribeWindow(win)
                            model.showWindowPicker = false
                        } label: {
                            VStack(alignment: .leading) {
                                Text(win.title).font(.headline)
                                Text("\(win.logical_rect.width)×\(win.logical_rect.height)")
                                    .font(.caption).foregroundStyle(.secondary)
                            }
                        }
                    }
                }
                .navigationTitle(i18n.t("picker.title"))
                .toolbar {
                    Button(i18n.t("btn.refresh")) {
                        model.remoteWindows = model.connected ? model.remoteWindows : []
                    }
                }
            }
        }
        .sheet(isPresented: $model.showClipboardSheet) {
            NavigationStack {
                VStack(spacing: 12) {
                    TextEditor(text: $model.clipboardDraft)
                        .frame(minHeight: 160)
                        .padding(8)
                        .background(Color.white.opacity(0.06))
                        .clipShape(RoundedRectangle(cornerRadius: 12))
                    Button(i18n.t("clip.send")) {
                        model.sendClipboardDraft()
                        model.showClipboardSheet = false
                    }
                    .buttonStyle(.borderedProminent)
                    Spacer()
                }
                .padding()
                .navigationTitle(i18n.t("clip.title"))
            }
        }
    }

    private var connectLandingView: some View {
        NavigationStack {
            Form {
                Section(i18n.t("section.network")) {
                    Picker(i18n.t("lang.label"), selection: $model.languagePref) {
                        ForEach(NNIOSLanguagePref.allCases) { lang in
                            Text(lang.label(using: i18n)).tag(lang)
                        }
                    }
                    Picker(i18n.t("policy.label"), selection: $model.policy) {
                        ForEach(NNIOSNetworkPolicy.allCases) { p in
                            Text(i18n.policyName(p)).tag(p)
                        }
                    }
                    if model.policy == .allowSelfHostedWan {
                        TextField(i18n.t("relay.placeholder"), text: $model.relayUrl)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                    }
                    Toggle(i18n.t("clipboard.sync"), isOn: $model.clipboardSyncEnabled)
                }

                Section(i18n.t("section.pair")) {
                    TextField("nnr1:...", text: $model.ticketInput)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    HStack {
                        Button(i18n.t("btn.scan_qr")) { model.showScanner = true }
                            .buttonStyle(.bordered)
                        Spacer()
                        Button(i18n.t("btn.connect")) { model.connectWithTicket() }
                            .buttonStyle(.borderedProminent)
                            .disabled(model.ticketInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                }

                if !model.knownHosts.isEmpty {
                    Section(i18n.t("section.saved")) {
                        ForEach(model.knownHosts) { host in
                            HStack {
                                VStack(alignment: .leading) {
                                    Text(host.label).font(.headline)
                                    Text(String(host.host_id.prefix(18)) + "...")
                                        .font(.caption.monospaced())
                                        .foregroundStyle(.secondary)
                                }
                                Spacer()
                                Button(i18n.t("btn.reconnect")) { model.connectPersisted(host) }
                                    .buttonStyle(.borderedProminent)
                            }
                        }
                    }
                }

                Section(i18n.t("section.status")) {
                    Text(model.statusText).font(.footnote).foregroundStyle(.secondary)
                }
            }
            .navigationTitle("NNRemote")
        }
    }

    private var remoteStageView: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                Text(model.pathBadge)
                    .font(.caption.monospaced())
                    .padding(.horizontal, 8)
                    .padding(.vertical, 4)
                    .background(Color.cyan.opacity(0.18))
                    .clipShape(Capsule())
                Button(model.activeTargetTitle) { model.showWindowPicker = true }
                    .font(.caption)
                    .lineLimit(1)
                if let modes = model.remoteDisplayModes, modes.supported, !modes.modes.isEmpty {
                    Menu {
                        Button(i18n.t("res.match_client")) {
                            model.matchThisDeviceResolution()
                        }
                        if modes.native_width > 0 && modes.native_height > 0 {
                            Button("\(i18n.t("res.restore")) (\(modes.native_width)×\(modes.native_height))") {
                                model.applyRemoteDisplayMode(width: 0, height: 0, refreshHz: 0)
                            }
                        }
                        Divider()
                        ForEach(modes.modes.prefix(12), id: \.self) { m in
                            Button {
                                model.applyRemoteDisplayMode(width: m.width, height: m.height, refreshHz: m.refresh_hz)
                            } label: {
                                if m.width == modes.current_width && m.height == modes.current_height {
                                    Label("\(m.width)×\(m.height)", systemImage: "checkmark")
                                } else {
                                    Text("\(m.width)×\(m.height)")
                                }
                            }
                        }
                    } label: {
                        Text("\(modes.current_width)×\(modes.current_height)")
                            .font(.caption.monospacedDigit())
                            .padding(.horizontal, 7)
                            .padding(.vertical, 3)
                            .background(Color.white.opacity(0.14))
                            .clipShape(Capsule())
                    }
                }
                if let scale = model.remoteDisplayScale, scale.supported, !scale.supported_scales_pct.isEmpty {
                    Menu {
                        ForEach(scale.supported_scales_pct, id: \.self) { pct in
                            Button {
                                model.applyRemoteDisplayScale(pct)
                            } label: {
                                let rec = pct == scale.recommended_scale_pct ? " (\(i18n.t("scale.rec")))" : ""
                                if pct == scale.current_scale_pct {
                                    Label("\(pct)%\(rec)", systemImage: "checkmark")
                                } else {
                                    Text("\(pct)%\(rec)")
                                }
                            }
                        }
                    } label: {
                        Text("\(scale.current_scale_pct)%")
                            .font(.caption.monospacedDigit())
                            .padding(.horizontal, 7)
                            .padding(.vertical, 3)
                            .background(Color.white.opacity(0.14))
                            .clipShape(Capsule())
                    }
                }
                Spacer()
                Button(model.trackpadMode ? i18n.t("mode.trackpad") : i18n.t("mode.touch")) {
                    model.trackpadMode.toggle()
                }
                .font(.caption)
                Button(i18n.t("btn.clipboard")) { model.showClipboardSheet = true }
                    .font(.caption)
                Button(i18n.t("btn.disconnect"), role: .destructive) { model.disconnect() }
                    .font(.caption)
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
            .background(Color.black.opacity(0.75))

            IOSMetalVideoRepresentable(canvas: model.canvas, trackpadMode: model.trackpadMode)
                .ignoresSafeArea(edges: .horizontal)

            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 8) {
                    keyBtn("Esc", hid: 0x29)
                    keyBtn("Tab", hid: 0x2B)
                    modBtn("Ctrl", hid: 0xE0)
                    modBtn("Alt", hid: 0xE2)
                    modBtn("Cmd", hid: 0xE3)
                    modBtn("Shift", hid: 0xE1)
                    keyBtn("↑", hid: 0x52)
                    keyBtn("↓", hid: 0x51)
                    keyBtn("←", hid: 0x50)
                    keyBtn("→", hid: 0x4F)
                    Button(i18n.t("btn.keyboard")) { model.canvas.toggleSoftKeyboard() }
                        .buttonStyle(.bordered)
                    Button(i18n.t("btn.right_click")) { model.canvas.sendRightClickAtCursor() }
                        .buttonStyle(.bordered)
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 6)
            }
            .background(Color.black.opacity(0.85))
        }
    }

    private func keyBtn(_ title: String, hid: UInt32) -> some View {
        Button(title) { model.tapVirtualKey(hid: hid) }
            .buttonStyle(.bordered)
            .font(.caption)
    }

    private func modBtn(_ title: String, hid: UInt32) -> some View {
        Button(title) { model.toggleModifier(hid: hid) }
            .buttonStyle(.bordered)
            .tint(model.activeMods.contains(hid) ? .cyan : .gray)
            .font(.caption)
    }
}

public struct NNRemoteIOSAppEntry: App {
    public init() {}

    public var body: some Scene {
        WindowGroup {
            NNRemoteIOSRootView()
        }
    }
}
