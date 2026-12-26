import Foundation
import CNNCore

/// 对应 `nn-core` 的网络策略枚举。
public enum NNNetworkPolicy: UInt8, CaseIterable, Identifiable, Sendable {
    case publicP2P = 5
    case lanAndTailnet = 2
    case tailnetOnly = 1
    case allowSelfHostedWan = 3
    case loopbackOnly = 4

    public var id: UInt8 { rawValue }

    public var displayName: String {
        switch self {
        case .publicP2P: return "自动公网打洞（推荐 · 免配置）"
        case .tailnetOnly: return "仅 Tailscale（严禁 LAN/公网）"
        case .lanAndTailnet: return "仅局域网 + Tailscale（无公网）"
        case .allowSelfHostedWan: return "自建公网中继（私有部署）"
        case .loopbackOnly: return "仅本机回环（自测）"
        }
    }
}

public enum NNVideoCodec: UInt8, Sendable {
    case h264_8Bit = 1
    case hevc8BitMain = 2
    case hevc10BitMain10 = 3
}

public enum NNFrameKind: UInt8, Sendable {
    case idrWithConfig = 1
    case predicted = 2
    case nonReference = 3
}

public enum NNShareScopeKind: UInt8 {
    case singleWindow = 1
    case authorizedApp = 2
    case display = 3
}

public enum NNCursorShape: UInt8 {
    case arrow = 1
    case iBeam = 2
    case pointer = 3
    case resizeEW = 4
    case resizeNS = 5
    case crosshair = 6
}

public struct NNKnownHostRecord: Codable, Identifiable, Equatable {
    public let host_id: String
    public let label: String
    public let direct_addrs: [String]
    public let relay_urls: [String]
    public let paired_at_unix_s: UInt64

    public var id: String { host_id }
}

public struct NNAuthorizedController: Codable, Identifiable, Equatable {
    public let controller_id: String
    public let label: String
    public let permissions: UInt32
    public let granted_at_unix_s: UInt64
    public let expires_at_unix_s: UInt64?
    public let revoked: Bool

    public var id: String { controller_id }
}

public struct NNPathSnapshot: Codable, Equatable {
    public let remote_addr: String
    public let is_selected: Bool
    public let is_direct_ip: Bool
    public let is_relay: Bool
    public let rtt_ms: Double
}

/// Parsec 风格 NAT / UPnP / 路径诊断快照（对应 Rust `nn_core::NatDiagnostics`）。
public struct NNNatDiagnostics: Codable, Equatable {
    public let policy: String
    public let local_udp_port: UInt16
    public let portmapper_enabled: Bool
    public let udp_v4: Bool
    public let udp_v6: Bool
    public let symmetric_nat: Bool?
    public let captive_portal: Bool?
    public let global_v4: String?
    public let global_v6: String?
    public let preferred_relay: String?
    public let active_path_kind: String
    public let active_rtt_ms: Double?
    public let diag_code: String
}

/// 远端 Windows 显示器 DPI 缩放快照（对应 Rust `nn_core::DisplayScaleInfo`）。
public struct NNDisplayScaleInfo: Codable, Equatable, Sendable {
    public let display_index: UInt32
    public let supported: Bool
    public let current_scale_pct: UInt32
    public let recommended_scale_pct: UInt32
    public let supported_scales_pct: [UInt32]
}

/// 单个显示器分辨率与刷新率档位（对应 Rust `nn_core::DisplayMode`）。
public struct NNDisplayMode: Codable, Equatable, Hashable, Sendable {
    public let width: UInt32
    public let height: UInt32
    public let refresh_hz: UInt32

    public init(width: UInt32, height: UInt32, refresh_hz: UInt32) {
        self.width = width
        self.height = height
        self.refresh_hz = refresh_hz
    }
}

/// Host 显示器可用分辨率快照（对应 Rust `nn_core::DisplayModesInfo`）。
public struct NNDisplayModesInfo: Codable, Equatable, Sendable {
    public let display_index: UInt32
    public let supported: Bool
    public let current_width: UInt32
    public let current_height: UInt32
    public let current_refresh_hz: UInt32
    public let native_width: UInt32
    public let native_height: UInt32
    public let modes: [NNDisplayMode]

    public init(
        display_index: UInt32,
        supported: Bool,
        current_width: UInt32,
        current_height: UInt32,
        current_refresh_hz: UInt32,
        native_width: UInt32,
        native_height: UInt32,
        modes: [NNDisplayMode]
    ) {
        self.display_index = display_index
        self.supported = supported
        self.current_width = current_width
        self.current_height = current_height
        self.current_refresh_hz = current_refresh_hz
        self.native_width = native_width
        self.native_height = native_height
        self.modes = modes
    }
}

/// Parsec / UU 远程风格流媒体偏好（帧率上限 / 码率上限 / 光标烘焙模式）。
public struct NNStreamPreferences: Equatable, Sendable {
    public let maxFps: UInt32
    public let maxBitrateMbps: UInt32
    public let showRemoteCursor: Bool

    public init(maxFps: UInt32 = 60, maxBitrateMbps: UInt32 = 0, showRemoteCursor: Bool = false) {
        self.maxFps = maxFps
        self.maxBitrateMbps = maxBitrateMbps
        self.showRemoteCursor = showRemoteCursor
    }
}

public struct NNRemoteWindowInfo: Codable, Identifiable, Equatable {
    public struct Rect: Codable, Equatable {
        public let x: Int32
        public let y: Int32
        public let width: UInt32
        public let height: UInt32

        public init(x: Int32, y: Int32, width: UInt32, height: UInt32) {
            self.x = x; self.y = y; self.width = width; self.height = height
        }
    }

    public let window_id: UInt64
    public let window_epoch: UInt64
    public let owner_window_id: UInt64?
    public let app_pid: UInt32
    public let title: String
    public let logical_rect: Rect
    public let backing_scale: Float
    public let minimized: Bool
    public let protected_content: Bool
    public let modal_blocked_by: UInt64?

    public var id: UInt64 { window_id }

    public init(
        window_id: UInt64,
        window_epoch: UInt64 = 1,
        owner_window_id: UInt64? = nil,
        app_pid: UInt32,
        title: String,
        logical_rect: Rect,
        backing_scale: Float,
        minimized: Bool = false,
        protected_content: Bool = false,
        modal_blocked_by: UInt64? = nil
    ) {
        self.window_id = window_id
        self.window_epoch = window_epoch
        self.owner_window_id = owner_window_id
        self.app_pid = app_pid
        self.title = title
        self.logical_rect = logical_rect
        self.backing_scale = backing_scale
        self.minimized = minimized
        self.protected_content = protected_content
        self.modal_blocked_by = modal_blocked_by
    }
}

public struct NNReceivedVideoFrame: Sendable {
    public let windowEpoch: UInt64
    public let geometryEpoch: UInt64
    public let codecConfigGen: UInt32
    public let segmentId: UInt64
    public let frameSeq: UInt64
    public let ptsUs: UInt64
    public let codec: NNVideoCodec
    public let kind: NNFrameKind
    public let codedWidth: UInt16
    public let codedHeight: UInt16
    public let visibleWidth: UInt16
    public let visibleHeight: UInt16
    public let data: Data
}

public struct NNInputEvent {
    public let windowEpoch: UInt64
    public let geometryEpoch: UInt64
    public let inputSeq: UInt64
    public let actionKind: UInt8
    public let button: UInt8
    public let scancode: UInt32
    public let normX: Float
    public let normY: Float
    public let deltaX: Float
    public let deltaY: Float
    public let utf8Text: String?

    public init(
        windowEpoch: UInt64,
        geometryEpoch: UInt64,
        inputSeq: UInt64,
        actionKind: UInt8,
        button: UInt8 = 0,
        scancode: UInt32 = 0,
        normX: Float = 0,
        normY: Float = 0,
        deltaX: Float = 0,
        deltaY: Float = 0,
        utf8Text: String? = nil
    ) {
        self.windowEpoch = windowEpoch
        self.geometryEpoch = geometryEpoch
        self.inputSeq = inputSeq
        self.actionKind = actionKind
        self.button = button
        self.scancode = scancode
        self.normX = normX
        self.normY = normY
        self.deltaX = deltaX
        self.deltaY = deltaY
        self.utf8Text = utf8Text
    }
}

/// 进程级 Tokio 运行时封装。
public final class NNRuntime: @unchecked Sendable {
    fileprivate let raw: OpaquePointer

    public init?() {
        guard let ptr = nn_runtime_create() else { return nil }
        self.raw = ptr
    }

    deinit {
        nn_runtime_destroy(raw)
    }

    public static func loadKnownHosts(dataDir: String) -> [NNKnownHostRecord] {
        let cstr: UnsafeMutablePointer<CChar>? = dataDir.withCString { nn_known_hosts_json($0) }
        guard let cstr else { return [] }
        defer { nn_string_free(cstr) }
        let json = String(cString: cstr)
        return (try? JSONDecoder().decode([NNKnownHostRecord].self, from: Data(json.utf8))) ?? []
    }

    public static func updateCheckUrls(customUrl: String? = nil) -> [String] {
        let cstr: UnsafeMutablePointer<CChar>? = if let custom = customUrl, !custom.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            custom.withCString { nn_update_check_urls_with_custom_json($0) }
        } else {
            nn_update_check_urls_json()
        }
        guard let cstr else {
            return ["https://api.github.com/repos/etheranl/nnremote/releases/latest"]
        }
        defer { nn_string_free(cstr) }
        let json = String(cString: cstr)
        return (try? JSONDecoder().decode([String].self, from: Data(json.utf8)))
            ?? ["https://api.github.com/repos/etheranl/nnremote/releases/latest"]
    }

    public static func parseReleaseForPlatform(
        currentVersion: String,
        releaseJson: String,
        platform: String = "macos-arm64",
        customMirror: String? = nil
    ) -> NNUpdateInfo? {
        let cstr: UnsafeMutablePointer<CChar>? = currentVersion.withCString { curPtr in
            releaseJson.withCString { jsonPtr in
                platform.withCString { platPtr in
                    if let mirror = customMirror, !mirror.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                        return mirror.withCString { mPtr in
                            nn_parse_release_for_platform_json(curPtr, jsonPtr, platPtr, mPtr)
                        }
                    } else {
                        return nn_parse_release_for_platform_json(curPtr, jsonPtr, platPtr, nil)
                    }
                }
            }
        }
        guard let cstr else { return nil }
        defer { nn_string_free(cstr) }
        let outJson = String(cString: cstr)
        return try? JSONDecoder().decode(NNUpdateInfo.self, from: Data(outJson.utf8))
    }

    public static func parseGithubRelease(currentVersion: String, releaseJson: String) -> NNUpdateInfo? {
        parseReleaseForPlatform(currentVersion: currentVersion, releaseJson: releaseJson, platform: "macos-arm64")
    }

    public static func extractSha256(fromSums sumsText: String, filename: String) -> String? {
        let cstr: UnsafeMutablePointer<CChar>? = sumsText.withCString { sPtr in
            filename.withCString { fPtr in
                nn_extract_sha256_for_file(sPtr, fPtr)
            }
        }
        guard let cstr else { return nil }
        defer { nn_string_free(cstr) }
        return String(cString: cstr)
    }
}

public struct NNUpdateInfo: Codable, Equatable, Sendable {
    public let current_version: String
    public let latest_version: String
    public let update_available: Bool
    public let html_url: String
    public let summary: String
    public let release_notes: String?
    public let published_at: String?
    public let download_url: String?
    public let download_filename: String?
    public let download_size: UInt64?
    public let sha256: String?
    public let sha256sums_url: String?
}

/// 被控端实时连入的控制端会话信息（供被控界面与桌面浮动胶囊实时显示谁正在连入、延迟与上行网速）。
public struct NNActiveSessionInfo: Codable, Identifiable, Equatable, Sendable {
    public let session_id: UInt64
    public let peer_id: String
    public let client_label: String
    public let remote_addr: String
    public let is_relay: Bool
    public let rtt_ms: Double
    public let read_only: Bool
    public let connected_at_unix_s: UInt64
    public let tx_bytes: UInt64
    public let rx_bytes: UInt64
    public let tx_bps: UInt64
    public let rx_bps: UInt64
    public let loss_pct: Float
    public let active_streams: UInt32

    public var id: UInt64 { session_id }
}

/// 主控端实时链路与吞吐遥测快照（供 Parsec 风格可调节性能看板使用）。
public struct NNSessionTelemetry: Codable, Equatable, Sendable {
    public let is_relay: Bool
    public let remote_addr: String
    public let rtt_ms: Double
    public let rx_bps: UInt64
    public let tx_bps: UInt64
    public let rx_bytes_total: UInt64
    public let tx_bytes_total: UInt64
    public let loss_pct: Float
    public let bbr_bandwidth_bps: UInt64?
    public let cwnd_bytes: UInt64
    public let fec_recovered_frames: UInt64
}

public struct NNReceivedFileInfo: Equatable {
    public let filename: String
    public let savedPath: String
    public let totalBytes: UInt64
}

public protocol NNHostDelegate: AnyObject {
    func hostDidReceiveSubscribe(windowEpoch: UInt64, scopeKind: NNShareScopeKind, targetId: UInt64, codec: NNVideoCodec)
    func hostDidReceiveUnsubscribe(windowEpoch: UInt64)
    func hostDidReceiveResize(windowEpoch: UInt64, logicalWidth: UInt32, logicalHeight: UInt32)
    func hostDidReceiveKeyFrameRequest(windowEpoch: UInt64, dueToCongestion: Bool)
    func hostDidReceiveInput(_ event: NNInputEvent)
    func hostDidRequestReleaseKeys(_ scancodes: [UInt32])
    func hostDidReceiveClipboardText(_ text: String)
    func hostDidUpdateBitrateTarget(bitrateBps: UInt32, fecRedundancyPct: UInt8)
    func hostDidReceiveFile(_ file: NNReceivedFileInfo)
    func hostDidQueryDisplayModes(displayIndex: UInt32) -> NNDisplayModesInfo?
    func hostDidSetDisplayMode(
        displayIndex: UInt32,
        width: UInt32,
        height: UInt32,
        refreshHz: UInt32,
        restoreOnDisconnect: Bool
    ) -> NNDisplayModesInfo?
    func hostDidUpdateStreamPreferences(_ prefs: NNStreamPreferences)
    func hostDidDisconnectSession()
}

public extension NNHostDelegate {
    func hostDidUpdateBitrateTarget(bitrateBps: UInt32, fecRedundancyPct: UInt8) {}
    func hostDidReceiveFile(_ file: NNReceivedFileInfo) {}
    func hostDidQueryDisplayModes(displayIndex: UInt32) -> NNDisplayModesInfo? { nil }
    func hostDidSetDisplayMode(
        displayIndex: UInt32,
        width: UInt32,
        height: UInt32,
        refreshHz: UInt32,
        restoreOnDisconnect: Bool
    ) -> NNDisplayModesInfo? { nil }
    func hostDidUpdateStreamPreferences(_ prefs: NNStreamPreferences) {}
    func hostDidDisconnectSession() {}
}

/// Rust Host 会话安全封装。
public final class NNHostBridge {
    private let runtime: NNRuntime
    private var raw: OpaquePointer?
    private weak var delegate: NNHostDelegate?
    private var unmanagedSelf: Unmanaged<NNHostBridge>?

    public init?(
        runtime: NNRuntime,
        dataDir: String,
        policy: NNNetworkPolicy,
        relayUrl: String? = nil,
        supportHevc8Bit: Bool = true,
        udpPort: UInt16 = 0,
        delegate: NNHostDelegate? = nil
    ) {
        self.runtime = runtime
        self.delegate = delegate

        let retained = Unmanaged.passRetained(self)
        self.unmanagedSelf = retained

        let cbs = NnHostCallbacksC(
            user_ctx: retained.toOpaque(),
            on_subscribe: { ctx, windowEpoch, scopeKindRaw, targetId, codecRaw in
                guard let ctx,
                      let kind = NNShareScopeKind(rawValue: scopeKindRaw),
                      let codec = NNVideoCodec(rawValue: codecRaw) else { return }
                let me = Unmanaged<NNHostBridge>.fromOpaque(ctx).takeUnretainedValue()
                me.delegate?.hostDidReceiveSubscribe(
                    windowEpoch: windowEpoch, scopeKind: kind, targetId: targetId, codec: codec
                )
            },
            on_unsubscribe: { ctx, windowEpoch in
                guard let ctx else { return }
                let me = Unmanaged<NNHostBridge>.fromOpaque(ctx).takeUnretainedValue()
                me.delegate?.hostDidReceiveUnsubscribe(windowEpoch: windowEpoch)
            },
            on_resize: { ctx, windowEpoch, w, h in
                guard let ctx else { return }
                let me = Unmanaged<NNHostBridge>.fromOpaque(ctx).takeUnretainedValue()
                me.delegate?.hostDidReceiveResize(windowEpoch: windowEpoch, logicalWidth: w, logicalHeight: h)
            },
            on_keyframe_requested: { ctx, windowEpoch, congested in
                guard let ctx else { return }
                let me = Unmanaged<NNHostBridge>.fromOpaque(ctx).takeUnretainedValue()
                me.delegate?.hostDidReceiveKeyFrameRequest(windowEpoch: windowEpoch, dueToCongestion: congested)
            },
            on_input: { ctx, evPtr in
                guard let ctx, let evPtr else { return }
                let ev = evPtr.pointee
                let text = ev.utf8_text.map { String(cString: $0) }
                let swiftEv = NNInputEvent(
                    windowEpoch: ev.window_epoch,
                    geometryEpoch: ev.geometry_epoch,
                    inputSeq: ev.input_seq,
                    actionKind: ev.action_kind,
                    button: ev.button,
                    scancode: ev.scancode,
                    normX: ev.norm_x,
                    normY: ev.norm_y,
                    deltaX: ev.delta_x,
                    deltaY: ev.delta_y,
                    utf8Text: text
                )
                let me = Unmanaged<NNHostBridge>.fromOpaque(ctx).takeUnretainedValue()
                me.delegate?.hostDidReceiveInput(swiftEv)
            },
            on_release_keys: { ctx, ptr, count in
                guard let ctx, let ptr, count > 0 else { return }
                let codes = Array(UnsafeBufferPointer(start: ptr, count: count))
                let me = Unmanaged<NNHostBridge>.fromOpaque(ctx).takeUnretainedValue()
                me.delegate?.hostDidRequestReleaseKeys(codes)
            },
            on_clipboard_text: { ctx, textPtr in
                guard let ctx, let textPtr else { return }
                let text = String(cString: textPtr)
                let me = Unmanaged<NNHostBridge>.fromOpaque(ctx).takeUnretainedValue()
                me.delegate?.hostDidReceiveClipboardText(text)
            },
            on_bitrate_target: { ctx, bitrateBps, fecPct in
                guard let ctx else { return }
                let me = Unmanaged<NNHostBridge>.fromOpaque(ctx).takeUnretainedValue()
                me.delegate?.hostDidUpdateBitrateTarget(bitrateBps: bitrateBps, fecRedundancyPct: fecPct)
            }
        )

        let started: OpaquePointer? = dataDir.withCString { dirPtr in
            if let relay = relayUrl, !relay.isEmpty {
                return relay.withCString { relayPtr in
                    nn_host_start_with_port(runtime.raw, dirPtr, policy.rawValue, relayPtr, supportHevc8Bit, udpPort, cbs)
                }
            } else {
                return nn_host_start_with_port(runtime.raw, dirPtr, policy.rawValue, nil, supportHevc8Bit, udpPort, cbs)
            }
        }

        guard let handle = started else {
            retained.release()
            self.unmanagedSelf = nil
            return nil
        }
        self.raw = handle

        nn_host_set_file_received_callback(handle, retained.toOpaque()) { ctx, namePtr, pathPtr, totalBytes in
            guard let ctx, let namePtr, let pathPtr else { return }
            let info = NNReceivedFileInfo(
                filename: String(cString: namePtr),
                savedPath: String(cString: pathPtr),
                totalBytes: totalBytes
            )
            let me = Unmanaged<NNHostBridge>.fromOpaque(ctx).takeUnretainedValue()
            me.delegate?.hostDidReceiveFile(info)
        }

        nn_host_set_display_callbacks(
            handle,
            retained.toOpaque(),
            { ctx, displayIndex, outBuf, outCap in
                guard let ctx, let outBuf, outCap > 0 else { return 0 }
                let me = Unmanaged<NNHostBridge>.fromOpaque(ctx).takeUnretainedValue()
                guard let info = me.delegate?.hostDidQueryDisplayModes(displayIndex: displayIndex),
                      let data = try? JSONEncoder().encode(info),
                      data.count <= outCap else { return 0 }
                data.withUnsafeBytes { raw in
                    guard let src = raw.baseAddress else { return }
                    memcpy(outBuf, src, data.count)
                }
                return data.count
            },
            { ctx, displayIndex, width, height, refreshHz, restoreOnDisconnect, outBuf, outCap in
                guard let ctx, let outBuf, outCap > 0 else { return -1 }
                let me = Unmanaged<NNHostBridge>.fromOpaque(ctx).takeUnretainedValue()
                guard let info = me.delegate?.hostDidSetDisplayMode(
                    displayIndex: displayIndex,
                    width: width,
                    height: height,
                    refreshHz: refreshHz,
                    restoreOnDisconnect: restoreOnDisconnect
                ),
                let data = try? JSONEncoder().encode(info),
                data.count <= outCap else { return -1 }
                data.withUnsafeBytes { raw in
                    guard let src = raw.baseAddress else { return }
                    memcpy(outBuf, src, data.count)
                }
                return Int32(data.count)
            },
            { ctx, maxFps, maxBitrateMbps, showRemoteCursor in
                guard let ctx else { return }
                let me = Unmanaged<NNHostBridge>.fromOpaque(ctx).takeUnretainedValue()
                me.delegate?.hostDidUpdateStreamPreferences(
                    NNStreamPreferences(
                        maxFps: maxFps,
                        maxBitrateMbps: maxBitrateMbps,
                        showRemoteCursor: showRemoteCursor
                    )
                )
            },
            { ctx in
                guard let ctx else { return }
                let me = Unmanaged<NNHostBridge>.fromOpaque(ctx).takeUnretainedValue()
                me.delegate?.hostDidDisconnectSession()
            }
        )
    }

    public var endpointId: String {
        guard let raw, let cstr = nn_host_endpoint_id(raw) else { return "" }
        defer { nn_string_free(cstr) }
        return String(cString: cstr)
    }

    public func networkDiagnostics() -> NNNatDiagnostics? {
        guard let raw, let cstr = nn_host_network_diagnostics_json(raw) else { return nil }
        defer { nn_string_free(cstr) }
        guard let data = String(cString: cstr).data(using: .utf8) else { return nil }
        return try? JSONDecoder().decode(NNNatDiagnostics.self, from: data)
    }

    public func issueTicket(ttlSecs: UInt64 = 300, readOnly: Bool = false) -> String? {
        guard let raw, let cstr = nn_host_issue_ticket(raw, ttlSecs, readOnly) else { return nil }
        defer { nn_string_free(cstr) }
        return String(cString: cstr)
    }

    public func authorizedControllers() -> [NNAuthorizedController] {
        guard let raw, let cstr = nn_host_authorized_controllers_json(raw) else { return [] }
        defer { nn_string_free(cstr) }
        let json = String(cString: cstr)
        return (try? JSONDecoder().decode([NNAuthorizedController].self, from: Data(json.utf8))) ?? []
    }

    /// 返回当前正在实时连入本机的控制端会话信息（来源设备名、IP/Relay、延迟、上行网速、权限等）。
    public func activeSessions() -> [NNActiveSessionInfo] {
        guard let raw, let cstr = nn_host_active_sessions_json(raw) else { return [] }
        defer { nn_string_free(cstr) }
        let json = String(cString: cstr)
        return (try? JSONDecoder().decode([NNActiveSessionInfo].self, from: Data(json.utf8))) ?? []
    }

    /// 主动踢断指定在线控制端会话（不吊销长期信任）。
    @discardableResult
    public func disconnectSession(id sessionId: UInt64) -> Bool {
        guard let raw else { return false }
        return nn_host_disconnect_session(raw, sessionId) == 0
    }

    @discardableResult
    public func revokeController(id: String) -> Bool {
        guard let raw else { return false }
        return id.withCString { nn_host_revoke_controller(raw, $0) == 0 }
    }

    @discardableResult
    public func updateWindows(_ windows: [NNRemoteWindowInfo]) -> Bool {
        guard let raw,
              let data = try? JSONEncoder().encode(windows),
              let json = String(data: data, encoding: .utf8) else { return false }
        return json.withCString { nn_host_update_windows_json(raw, $0) == 0 }
    }

    @discardableResult
    public func sendClipboardText(_ text: String) -> Int32 {
        guard let raw else { return -1 }
        return text.withCString { nn_host_send_clipboard_text(raw, $0) }
    }

    @discardableResult
    public func sendCursorShape(_ shape: NNCursorShape, visible: Bool = true, capturedInVideo: Bool = false) -> Int32 {
        guard let raw else { return -1 }
        return nn_host_send_cursor_shape(raw, shape.rawValue, visible, capturedInVideo)
    }

    @discardableResult
    public func pushAudioPcm(ptsUs: UInt64, sampleRate: UInt32, channels: UInt8, samples: [Int16]) -> Int32 {
        guard let raw, !samples.isEmpty else { return 0 }
        return samples.withUnsafeBufferPointer { buf in
            guard let base = buf.baseAddress else { return 0 }
            return nn_host_push_audio_pcm(raw, ptsUs, sampleRate, channels, base, buf.count)
        }
    }

    @discardableResult
    public func pushVideoFrame(
        windowEpoch: UInt64,
        geometryEpoch: UInt64,
        codecConfigGen: UInt32,
        segmentId: UInt64,
        frameSeq: UInt64,
        ptsUs: UInt64,
        codec: NNVideoCodec,
        kind: NNFrameKind,
        codedWidth: UInt16,
        codedHeight: UInt16,
        visibleWidth: UInt16,
        visibleHeight: UInt16,
        payload: Data
    ) -> Int32 {
        guard let raw, !payload.isEmpty else { return -1 }
        var hdr = NnVideoFrameHeaderC(
            window_epoch: windowEpoch,
            geometry_epoch: geometryEpoch,
            codec_config_gen: codecConfigGen,
            segment_id: segmentId,
            frame_seq: frameSeq,
            pts_us: ptsUs,
            codec: codec.rawValue,
            kind: kind.rawValue,
            coded_width: codedWidth,
            coded_height: codedHeight,
            visible_width: visibleWidth,
            visible_height: visibleHeight
        )
        return payload.withUnsafeBytes { buf in
            guard let base = buf.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return -1 }
            return nn_host_push_video_frame(raw, &hdr, base, buf.count)
        }
    }

    public func stop() {
        if let raw {
            nn_host_stop(raw)
            self.raw = nil
        }
        if let u = unmanagedSelf {
            u.release()
            unmanagedSelf = nil
        }
    }

    deinit {
        stop()
    }
}

/// Rust Controller 会话安全封装。
public final class NNControllerBridge: @unchecked Sendable {
    private let runtime: NNRuntime
    private var raw: OpaquePointer?
    private let onVideoFrame: (NNReceivedVideoFrame) -> Void
    private let onClipboardText: ((String) -> Void)?
    private let onCursorShape: ((NNCursorShape, Bool, Bool) -> Void)?
    private var onAudioPcm: ((UInt64, UInt32, UInt8, UnsafePointer<Int16>, Int) -> Void)?
    private var onFileReceived: ((NNReceivedFileInfo) -> Void)?
    private var unmanagedSelf: Unmanaged<NNControllerBridge>?

    private func makeCallbacks(retained: Unmanaged<NNControllerBridge>) -> NnControllerCallbacksC {
        NnControllerCallbacksC(
            user_ctx: retained.toOpaque(),
            on_video_frame: { ctx, hdrPtr, dataPtr, len in
                guard let ctx, let hdrPtr, let dataPtr, len > 0 else { return }
                let h = hdrPtr.pointee
                guard let codec = NNVideoCodec(rawValue: h.codec),
                      let kind = NNFrameKind(rawValue: h.kind) else { return }
                let copied = Data(bytes: dataPtr, count: len)
                let frame = NNReceivedVideoFrame(
                    windowEpoch: h.window_epoch,
                    geometryEpoch: h.geometry_epoch,
                    codecConfigGen: h.codec_config_gen,
                    segmentId: h.segment_id,
                    frameSeq: h.frame_seq,
                    ptsUs: h.pts_us,
                    codec: codec,
                    kind: kind,
                    codedWidth: h.coded_width,
                    codedHeight: h.coded_height,
                    visibleWidth: h.visible_width,
                    visibleHeight: h.visible_height,
                    data: copied
                )
                let me = Unmanaged<NNControllerBridge>.fromOpaque(ctx).takeUnretainedValue()
                me.onVideoFrame(frame)
            },
            on_clipboard_text: { ctx, textPtr in
                guard let ctx, let textPtr else { return }
                let text = String(cString: textPtr)
                let me = Unmanaged<NNControllerBridge>.fromOpaque(ctx).takeUnretainedValue()
                me.onClipboardText?(text)
            },
            on_cursor_shape: { ctx, shapeRaw, visible, capturedInVideo in
                guard let ctx, let shape = NNCursorShape(rawValue: shapeRaw) else { return }
                let me = Unmanaged<NNControllerBridge>.fromOpaque(ctx).takeUnretainedValue()
                me.onCursorShape?(shape, visible, capturedInVideo)
            }
        )
    }

    public init?(
        runtime: NNRuntime,
        dataDir: String,
        policy: NNNetworkPolicy,
        relayUrl: String? = nil,
        ticket: String,
        clientLabel: String = "macOS-NNRemote",
        supportHevc8Bit: Bool = true,
        onVideoFrame: @escaping (NNReceivedVideoFrame) -> Void,
        onClipboardText: ((String) -> Void)? = nil,
        onCursorShape: ((NNCursorShape, Bool, Bool) -> Void)? = nil
    ) {
        self.runtime = runtime
        self.onVideoFrame = onVideoFrame
        self.onClipboardText = onClipboardText
        self.onCursorShape = onCursorShape

        let retained = Unmanaged.passRetained(self)
        self.unmanagedSelf = retained
        let cbs = makeCallbacks(retained: retained)

        let connected: OpaquePointer? = dataDir.withCString { dirPtr in
            ticket.withCString { ticketPtr in
                clientLabel.withCString { labelPtr in
                    if let relay = relayUrl, !relay.isEmpty {
                        return relay.withCString { relayPtr in
                            nn_controller_connect_ticket(
                                runtime.raw, dirPtr, policy.rawValue, relayPtr,
                                ticketPtr, labelPtr, supportHevc8Bit, cbs
                            )
                        }
                    } else {
                        return nn_controller_connect_ticket(
                            runtime.raw, dirPtr, policy.rawValue, nil,
                            ticketPtr, labelPtr, supportHevc8Bit, cbs
                        )
                    }
                }
            }
        }

        guard let handle = connected else {
            retained.release()
            self.unmanagedSelf = nil
            return nil
        }
        self.raw = handle
    }

    /// 通过持久化 `EndpointId` 一键免票据重连已配对 Host。
    public init?(
        runtime: NNRuntime,
        dataDir: String,
        policy: NNNetworkPolicy,
        relayUrl: String? = nil,
        persistedHostId: String,
        clientLabel: String = "macOS-NNRemote",
        supportHevc8Bit: Bool = true,
        onVideoFrame: @escaping (NNReceivedVideoFrame) -> Void,
        onClipboardText: ((String) -> Void)? = nil,
        onCursorShape: ((NNCursorShape, Bool, Bool) -> Void)? = nil
    ) {
        self.runtime = runtime
        self.onVideoFrame = onVideoFrame
        self.onClipboardText = onClipboardText
        self.onCursorShape = onCursorShape

        let retained = Unmanaged.passRetained(self)
        self.unmanagedSelf = retained
        let cbs = makeCallbacks(retained: retained)

        let connected: OpaquePointer? = dataDir.withCString { dirPtr in
            persistedHostId.withCString { hostPtr in
                clientLabel.withCString { labelPtr in
                    if let relay = relayUrl, !relay.isEmpty {
                        return relay.withCString { relayPtr in
                            nn_controller_connect_persisted(
                                runtime.raw, dirPtr, policy.rawValue, relayPtr,
                                hostPtr, labelPtr, supportHevc8Bit, cbs
                            )
                        }
                    } else {
                        return nn_controller_connect_persisted(
                            runtime.raw, dirPtr, policy.rawValue, nil,
                            hostPtr, labelPtr, supportHevc8Bit, cbs
                        )
                    }
                }
            }
        }

        guard let handle = connected else {
            retained.release()
            self.unmanagedSelf = nil
            return nil
        }
        self.raw = handle
    }

    public var sessionEpoch: UInt64 {
        guard let raw else { return 0 }
        return nn_controller_session_epoch(raw)
    }

    public func paths() -> [NNPathSnapshot] {
        guard let raw, let cstr = nn_controller_paths_json(raw) else { return [] }
        defer { nn_string_free(cstr) }
        let json = String(cString: cstr)
        return (try? JSONDecoder().decode([NNPathSnapshot].self, from: Data(json.utf8))) ?? []
    }

    public func listWindows() -> [NNRemoteWindowInfo] {
        guard let raw, let cstr = nn_controller_list_windows_json(raw) else { return [] }
        defer { nn_string_free(cstr) }
        let json = String(cString: cstr)
        return (try? JSONDecoder().decode([NNRemoteWindowInfo].self, from: Data(json.utf8))) ?? []
    }

    public func subscribe(
        scopeKind: NNShareScopeKind,
        targetId: UInt64,
        preferredCodec: NNVideoCodec? = nil
    ) -> (windowEpoch: UInt64, geometryEpoch: UInt64, codec: NNVideoCodec)? {
        guard let raw else { return nil }
        var wEp: UInt64 = 0
        var gEp: UInt64 = 0
        var codecOut: UInt8 = 0
        let rc = nn_controller_subscribe_target(
            raw,
            scopeKind.rawValue,
            targetId,
            preferredCodec?.rawValue ?? 0,
            &wEp,
            &gEp,
            &codecOut
        )
        guard rc == 0, let codec = NNVideoCodec(rawValue: codecOut) else { return nil }
        return (wEp, gEp, codec)
    }

    @discardableResult
    public func unsubscribe(windowEpoch: UInt64) -> Bool {
        guard let raw else { return false }
        return nn_controller_unsubscribe_target(raw, windowEpoch) == 0
    }

    @discardableResult
    public func requestResize(requestId: UInt64, windowEpoch: UInt64, logicalW: UInt32, logicalH: UInt32) -> Bool {
        guard let raw else { return false }
        return nn_controller_request_resize(raw, requestId, windowEpoch, logicalW, logicalH) == 0
    }

    @discardableResult
    public func requestKeyFrame(windowEpoch: UInt64, dueToCongestion: Bool = false) -> Bool {
        guard let raw else { return false }
        return nn_controller_request_keyframe(raw, windowEpoch, dueToCongestion) == 0
    }

    @discardableResult
    public func acquireInputLease(ttlMs: UInt64 = 5000) -> Bool {
        guard let raw else { return false }
        return nn_controller_acquire_input_lease(raw, ttlMs) == 0
    }

    @discardableResult
    public func sendInput(_ event: NNInputEvent) -> Bool {
        guard let raw else { return false }
        var ev = NnInputEventC(
            window_epoch: event.windowEpoch,
            geometry_epoch: event.geometryEpoch,
            input_seq: event.inputSeq,
            action_kind: event.actionKind,
            button: event.button,
            scancode: event.scancode,
            norm_x: event.normX,
            norm_y: event.normY,
            delta_x: event.deltaX,
            delta_y: event.deltaY,
            utf8_text: nil
        )
        if let text = event.utf8Text {
            return text.withCString { ptr in
                ev.utf8_text = ptr
                return nn_controller_send_input(raw, &ev) == 0
            }
        }
        return nn_controller_send_input(raw, &ev) == 0
    }

    @discardableResult
    public func sendClipboardText(_ text: String) -> Bool {
        guard let raw else { return false }
        return text.withCString { nn_controller_send_clipboard_text(raw, $0) == 0 }
    }

    public func setAudioHandler(_ handler: ((UInt64, UInt32, UInt8, UnsafePointer<Int16>, Int) -> Void)?) {
        self.onAudioPcm = handler
        guard let raw, let retained = unmanagedSelf else { return }
        if handler == nil {
            nn_controller_set_audio_callback(raw, nil, nil)
        } else {
            nn_controller_set_audio_callback(raw, retained.toOpaque()) { ctx, pts, sr, ch, ptr, count in
                guard let ctx, let ptr, count > 0 else { return }
                let me = Unmanaged<NNControllerBridge>.fromOpaque(ctx).takeUnretainedValue()
                me.onAudioPcm?(pts, sr, ch, ptr, count)
            }
        }
    }

    public func setFileReceivedHandler(_ handler: ((NNReceivedFileInfo) -> Void)?) {
        self.onFileReceived = handler
        guard let raw, let retained = unmanagedSelf else { return }
        if handler == nil {
            nn_controller_set_file_received_callback(raw, nil, nil)
        } else {
            nn_controller_set_file_received_callback(raw, retained.toOpaque()) { ctx, namePtr, pathPtr, totalBytes in
                guard let ctx, let namePtr, let pathPtr else { return }
                let info = NNReceivedFileInfo(
                    filename: String(cString: namePtr),
                    savedPath: String(cString: pathPtr),
                    totalBytes: totalBytes
                )
                let me = Unmanaged<NNControllerBridge>.fromOpaque(ctx).takeUnretainedValue()
                me.onFileReceived?(info)
            }
        }
    }

    @discardableResult
    public func sendFile(path: String) -> Bool {
        guard let raw else { return false }
        return path.withCString { nn_controller_send_file(raw, $0) == 0 }
    }

    public var isAlive: Bool {
        guard let raw else { return false }
        return nn_controller_is_alive(raw)
    }

    public func networkDiagnostics() -> NNNatDiagnostics? {
        guard let raw, let cstr = nn_controller_network_diagnostics_json(raw) else { return nil }
        defer { nn_string_free(cstr) }
        guard let data = String(cString: cstr).data(using: .utf8) else { return nil }
        return try? JSONDecoder().decode(NNNatDiagnostics.self, from: data)
    }

    /// 采集主控端实时网速、延迟、丢包率与 BBR3 带宽遥测快照（供 Parsec 风格实时性能看板）。
    public func telemetry() -> NNSessionTelemetry? {
        guard let raw, let cstr = nn_controller_telemetry_json(raw) else { return nil }
        defer { nn_string_free(cstr) }
        guard let data = String(cString: cstr).data(using: .utf8) else { return nil }
        return try? JSONDecoder().decode(NNSessionTelemetry.self, from: data)
    }

    /// 查询远端显示器 DPI 缩放倍率及支持档位（仅 Windows 被控端返回 `supported == true`）。
    public func getDisplayScale(displayIndex: UInt32 = 0) -> NNDisplayScaleInfo? {
        guard let raw, let cstr = nn_controller_get_display_scale_json(raw, displayIndex) else { return nil }
        defer { nn_string_free(cstr) }
        guard let data = String(cString: cstr).data(using: .utf8) else { return nil }
        return try? JSONDecoder().decode(NNDisplayScaleInfo.self, from: data)
    }

    /// 实时调整远端 Windows 显示器 DPI 缩放倍率（如 100 / 125 / 150 / 175 / 200），无需注销。
    public func setDisplayScale(displayIndex: UInt32 = 0, scalePct: UInt32) -> NNDisplayScaleInfo? {
        guard let raw, let cstr = nn_controller_set_display_scale_json(raw, displayIndex, scalePct) else { return nil }
        defer { nn_string_free(cstr) }
        guard let data = String(cString: cstr).data(using: .utf8) else { return nil }
        return try? JSONDecoder().decode(NNDisplayScaleInfo.self, from: data)
    }

    /// 查询远端 Host 显示器可用分辨率列表与当前分辨率（Windows & macOS 原生支持）。
    public func getDisplayModes(displayIndex: UInt32 = 0) -> NNDisplayModesInfo? {
        guard let raw, let cstr = nn_controller_get_display_modes_json(raw, displayIndex) else { return nil }
        defer { nn_string_free(cstr) }
        guard let data = String(cString: cstr).data(using: .utf8) else { return nil }
        return try? JSONDecoder().decode(NNDisplayModesInfo.self, from: data)
    }

    /// 切换远端 Host 分辨率（`width == 0 && height == 0` 表示恢复被控端原始分辨率）。
    public func setDisplayMode(
        displayIndex: UInt32 = 0,
        width: UInt32,
        height: UInt32,
        refreshHz: UInt32 = 60,
        restoreOnDisconnect: Bool = true
    ) -> NNDisplayModesInfo? {
        guard let raw, let cstr = nn_controller_set_display_mode_json(
            raw, displayIndex, width, height, refreshHz, restoreOnDisconnect
        ) else { return nil }
        defer { nn_string_free(cstr) }
        guard let data = String(cString: cstr).data(using: .utf8) else { return nil }
        return try? JSONDecoder().decode(NNDisplayModesInfo.self, from: data)
    }

    /// 实时下发帧率上限、最大码率上限（Mbps，0=自动 ABR）与光标显示模式。
    @discardableResult
    public func setStreamPreferences(_ prefs: NNStreamPreferences) -> Bool {
        guard let raw else { return false }
        return nn_controller_set_stream_prefs(raw, prefs.maxFps, prefs.maxBitrateMbps, prefs.showRemoteCursor) == 0
    }

    public func disconnect() {
        if let raw {
            nn_controller_disconnect(raw)
            self.raw = nil
        }
        if let u = unmanagedSelf {
            u.release()
            unmanagedSelf = nil
        }
    }

    deinit {
        disconnect()
    }
}
