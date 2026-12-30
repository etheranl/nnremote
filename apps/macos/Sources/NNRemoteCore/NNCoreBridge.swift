import Foundation
import CNNCore

/// 对应 `nn-core` 的网络策略枚举（首项为默认「自动」，其余各档严格对应独立连接方式）。
public enum NNNetworkPolicy: UInt8, CaseIterable, Identifiable, Sendable {
    case auto = 6
    case publicP2P = 5
    case lanOnly = 7
    case tailnetOnly = 1
    case lanAndTailnet = 2
    case allowSelfHostedWan = 3
    case loopbackOnly = 4

    public var id: UInt8 { rawValue }

    public var displayName: String {
        switch self {
        case .auto: return "自动（按速度优选最快路径 · 推荐）"
        case .publicP2P: return "公网 P2P 打洞（跨网直连）"
        case .lanOnly: return "仅局域网（禁止公网）"
        case .tailnetOnly: return "仅 Tailscale（禁止公网）"
        case .lanAndTailnet: return "局域网 + Tailscale（禁止公网）"
        case .allowSelfHostedWan: return "自建公网中继（私有部署）"
        case .loopbackOnly: return "仅本机回环（自测）"
        }
    }
}

/// 根据活动连接路径识别直连类型，让用户直观看到「自动」模式已优选局域网 / Tailscale / IPv6 / P2P 或回退中继。
public enum NNConnectionTransportKind: Sendable, Equatable {
    case lanDirect
    case tailscaleDirect
    case ipv6Direct
    case p2pDirect
    case relay

    public static func cleanRemoteAddr(_ raw: String) -> String {
        if raw.hasPrefix("ip:") { return String(raw.dropFirst(3)) }
        if raw.hasPrefix("relay:") { return String(raw.dropFirst(6)) }
        return raw
    }

    public static func classify(isRelay: Bool, remoteAddr: String) -> Self {
        if isRelay { return .relay }
        let host = cleanRemoteAddr(remoteAddr)
        if host.hasPrefix("["), let close = host.firstIndex(of: "]") {
            let ip6 = String(host[host.index(after: host.startIndex)..<close]).lowercased()
            if ip6.hasPrefix("fd7a:115c:a1e0:") { return .tailscaleDirect }
            if ip6.hasPrefix("fc") || ip6.hasPrefix("fd") { return .lanDirect }
            return .ipv6Direct
        }
        let ip4Str = host.split(separator: ":").first.map(String.init) ?? host
        let octets = ip4Str.split(separator: ".").compactMap { UInt8($0) }
        if octets.count == 4 {
            let a = octets[0], b = octets[1]
            if a == 100 && (64...127).contains(b) { return .tailscaleDirect }
            if a == 10 || (a == 192 && b == 168) || (a == 172 && (16...31).contains(b)) {
                return .lanDirect
            }
        }
        return .p2pDirect
    }

    public var i18nKey: String {
        switch self {
        case .lanDirect: return "path.lan"
        case .tailscaleDirect: return "path.tailscale"
        case .ipv6Direct: return "path.ipv6"
        case .p2pDirect: return "path.p2p"
        case .relay: return "path.relay"
        }
    }

    public var shortLabel: String {
        switch self {
        case .lanDirect: return "LAN"
        case .tailscaleDirect: return "Tailscale"
        case .ipv6Direct: return "IPv6"
        case .p2pDirect: return "P2P"
        case .relay: return "Relay"
        }
    }

    public var detailLabel: String {
        switch self {
        case .lanDirect: return "LAN Direct"
        case .tailscaleDirect: return "Tailscale Direct"
        case .ipv6Direct: return "IPv6 Direct"
        case .p2pDirect: return "P2P Direct"
        case .relay: return "Relay"
        }
    }
}

public enum NNVideoCodec: UInt8, Sendable {
    case h264_8Bit = 1
    case hevc8BitMain = 2
    case hevc10BitMain10 = 3
    case hevc8Bit444 = 4
    case hevc10Bit444 = 5

    public var isHevc: Bool { self != .h264_8Bit }
    public var is10Bit: Bool { self == .hevc10BitMain10 || self == .hevc10Bit444 }
    public var is444: Bool { self == .hevc8Bit444 || self == .hevc10Bit444 }
}

public enum NNVideoColorSpace: UInt8, Sendable {
    case sdrBt709 = 0
    case hdr10PqBt2020 = 1
}

/// 对应 Rust `nn_core::CodecCapabilities` JSON，供 C-ABI v2 握手传入实测能力。
public struct NNCodecCapabilities: Codable, Equatable, Sendable {
    public var h264_8bit: Bool
    public var hevc_8bit_main: Bool
    public var hevc_10bit_main10: Bool
    public var max_width: UInt32
    public var max_height: UInt32
    public var max_fps: UInt32
    public var hevc_8bit_444: Bool
    public var hevc_10bit_444: Bool
    public var hdr10_pq: Bool
    public var max_bitrate_mbps: UInt32
    public var max_fps_444: UInt32
    public var max_fps_hdr10: UInt32

    public init(
        h264_8bit: Bool = true,
        hevc_8bit_main: Bool = false,
        hevc_10bit_main10: Bool = false,
        max_width: UInt32 = 3840,
        max_height: UInt32 = 2160,
        max_fps: UInt32 = 144,
        hevc_8bit_444: Bool = false,
        hevc_10bit_444: Bool = false,
        hdr10_pq: Bool = false,
        max_bitrate_mbps: UInt32 = 500,
        max_fps_444: UInt32 = 0,
        max_fps_hdr10: UInt32 = 0
    ) {
        self.h264_8bit = h264_8bit
        self.hevc_8bit_main = hevc_8bit_main
        self.hevc_10bit_main10 = hevc_10bit_main10
        self.max_width = max_width
        self.max_height = max_height
        self.max_fps = max_fps
        self.hevc_8bit_444 = hevc_8bit_444
        self.hevc_10bit_444 = hevc_10bit_444
        self.hdr10_pq = hdr10_pq
        self.max_bitrate_mbps = max_bitrate_mbps
        self.max_fps_444 = max_fps_444
        self.max_fps_hdr10 = max_fps_hdr10
    }

    public func toJsonString() -> String? {
        guard let data = try? JSONEncoder().encode(self) else { return nil }
        return String(data: data, encoding: .utf8)
    }
}

public enum NNFrameKind: UInt8, Sendable {
    case idrWithConfig = 1
    case predicted = 2
    case nonReference = 3
}

public enum NNShareScopeKind: UInt8, Sendable {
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

public struct NNPathSnapshot: Codable, Equatable, Sendable {
    public let remote_addr: String
    public let is_selected: Bool
    public let is_direct_ip: Bool
    public let is_relay: Bool
    public let rtt_ms: Double
    public let rx_bps: UInt64
    public let tx_bps: UInt64
    public let peak_bps: UInt64
    public let max_bandwidth_bps: UInt64
    public let protocol_cap_bps: UInt64
    public let cwnd_bytes: UInt64
    public let loss_pct: Float
    public let is_probed_candidate: Bool
    public let host_bbr_bandwidth_bps: UInt64
    public let queue_delay_ms: Double
    public let bandwidth_measured: Bool
    public let is_low_bandwidth_trap: Bool

    public init(
        remote_addr: String,
        is_selected: Bool,
        is_direct_ip: Bool,
        is_relay: Bool,
        rtt_ms: Double,
        rx_bps: UInt64 = 0,
        tx_bps: UInt64 = 0,
        peak_bps: UInt64 = 0,
        max_bandwidth_bps: UInt64 = 0,
        protocol_cap_bps: UInt64 = 0,
        cwnd_bytes: UInt64 = 0,
        loss_pct: Float = 0,
        is_probed_candidate: Bool = false,
        host_bbr_bandwidth_bps: UInt64 = 0,
        queue_delay_ms: Double = 0,
        bandwidth_measured: Bool = false,
        is_low_bandwidth_trap: Bool = false
    ) {
        self.remote_addr = remote_addr
        self.is_selected = is_selected
        self.is_direct_ip = is_direct_ip
        self.is_relay = is_relay
        self.rtt_ms = rtt_ms
        self.rx_bps = rx_bps
        self.tx_bps = tx_bps
        self.peak_bps = peak_bps
        self.max_bandwidth_bps = max_bandwidth_bps
        self.protocol_cap_bps = protocol_cap_bps
        self.cwnd_bytes = cwnd_bytes
        self.loss_pct = loss_pct
        self.is_probed_candidate = is_probed_candidate
        self.host_bbr_bandwidth_bps = host_bbr_bandwidth_bps
        self.queue_delay_ms = queue_delay_ms
        self.bandwidth_measured = bandwidth_measured
        self.is_low_bandwidth_trap = is_low_bandwidth_trap
    }

    private enum CodingKeys: String, CodingKey {
        case remote_addr, is_selected, is_direct_ip, is_relay, rtt_ms
        case rx_bps, tx_bps, peak_bps, max_bandwidth_bps, protocol_cap_bps
        case cwnd_bytes, loss_pct, is_probed_candidate
        case host_bbr_bandwidth_bps, queue_delay_ms, bandwidth_measured, is_low_bandwidth_trap
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        remote_addr = try c.decode(String.self, forKey: .remote_addr)
        is_selected = try c.decode(Bool.self, forKey: .is_selected)
        is_direct_ip = try c.decode(Bool.self, forKey: .is_direct_ip)
        is_relay = try c.decode(Bool.self, forKey: .is_relay)
        rtt_ms = try c.decode(Double.self, forKey: .rtt_ms)
        rx_bps = try c.decodeIfPresent(UInt64.self, forKey: .rx_bps) ?? 0
        tx_bps = try c.decodeIfPresent(UInt64.self, forKey: .tx_bps) ?? 0
        peak_bps = try c.decodeIfPresent(UInt64.self, forKey: .peak_bps) ?? 0
        let defaultCap: UInt64 = is_relay ? 12_000_000 : 500_000_000
        protocol_cap_bps = try c.decodeIfPresent(UInt64.self, forKey: .protocol_cap_bps) ?? defaultCap
        max_bandwidth_bps = try c.decodeIfPresent(UInt64.self, forKey: .max_bandwidth_bps) ?? protocol_cap_bps
        cwnd_bytes = try c.decodeIfPresent(UInt64.self, forKey: .cwnd_bytes) ?? 0
        loss_pct = try c.decodeIfPresent(Float.self, forKey: .loss_pct) ?? 0
        is_probed_candidate = try c.decodeIfPresent(Bool.self, forKey: .is_probed_candidate) ?? false
        host_bbr_bandwidth_bps = try c.decodeIfPresent(UInt64.self, forKey: .host_bbr_bandwidth_bps) ?? 0
        queue_delay_ms = try c.decodeIfPresent(Double.self, forKey: .queue_delay_ms) ?? 0
        bandwidth_measured = try c.decodeIfPresent(Bool.self, forKey: .bandwidth_measured) ?? false
        is_low_bandwidth_trap = try c.decodeIfPresent(Bool.self, forKey: .is_low_bandwidth_trap) ?? false
    }
}

/// 单通道主动突发测速结果（对应 Rust `nn_core::ChannelProbeResult`）。
public struct NNChannelProbeResult: Codable, Equatable, Sendable, Identifiable {
    public var id: UInt8 { policy_id }
    public let policy_id: UInt8
    public let channel_kind: String
    public let reachable: Bool
    public let is_relay: Bool
    public let remote_addr: String
    public let idle_rtt_ms: Double
    public let loaded_rtt_ms: Double
    public let measured_bandwidth_bps: UInt64
    public let protocol_cap_bps: UInt64
    public let score: Double
    public let is_low_bandwidth_trap: Bool
    public let note: String
}

/// 一次全通道顺序主动测速的汇总报告（对应 Rust `nn_core::ChannelProbeReport`）。
public struct NNChannelProbeReport: Codable, Equatable, Sendable {
    public let host_id: String
    public let high_spec_target: Bool
    public let measured_at_unix_s: UInt64
    public let channels: [NNChannelProbeResult]
    public let recommended_policy_id: UInt8?
    public let recommended_channel_kind: String?
    public let recommendation_reason: String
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

/// Parsec / UU 远程风格流媒体偏好（帧率上限 / 码率上限 / HDR / 4:4:4 / 光标烘焙模式）。
public struct NNVideoStatus: Decodable, Sendable, Equatable {
    public let negotiatedLimit: UInt32
    public let effectiveFps: UInt32?
    public let confirmed: Bool
    public let peerMinor: UInt16?
    public let lastAccepted: Bool?
    public let geometry: UInt64
    public let brokenThrough: UInt64?
    public let colorSpace: String?
    public let chroma: String?
    public let sdrWhiteNits: UInt16?
    public let maxLuminanceNits: UInt16?
    public let codecConfigGen: UInt32?
    public let codec: UInt8?
}

public struct NNStreamPreferences: Equatable, Sendable {
    public let maxFps: UInt32
    public let maxBitrateMbps: UInt32
    public let showRemoteCursor: Bool
    public let prefer444: Bool
    public let preferHdr: Bool

    public init(
        maxFps: UInt32 = 60,
        maxBitrateMbps: UInt32 = 0,
        showRemoteCursor: Bool = false,
        prefer444: Bool = false,
        preferHdr: Bool = false
    ) {
        self.maxFps = maxFps
        self.maxBitrateMbps = maxBitrateMbps
        self.showRemoteCursor = showRemoteCursor
        self.prefer444 = prefer444
        self.preferHdr = preferHdr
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
    /// 仅用于本进程区分重连前后的回调，不上网、不写入日志。
    public let connectionID: UUID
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

    /// 顺序主动探测目标主机各独立通道（LAN / Tailscale / 公网 P2P / 自建中继）的真实带宽与空载/满载延迟。
    public func probeChannels(
        dataDir: String,
        hostId: String,
        relayUrl: String? = nil,
        clientLabel: String = "macOS-NNRemote",
        highSpecTarget: Bool = false
    ) -> NNChannelProbeReport? {
        let cstr: UnsafeMutablePointer<CChar>? = dataDir.withCString { dirPtr in
            hostId.withCString { hostPtr in
                clientLabel.withCString { labelPtr in
                    if let relay = relayUrl, !relay.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                        return relay.withCString { relayPtr in
                            nn_probe_channels_json(raw, dirPtr, hostPtr, relayPtr, labelPtr, highSpecTarget ? 1 : 0)
                        }
                    } else {
                        return nn_probe_channels_json(raw, dirPtr, hostPtr, nil, labelPtr, highSpecTarget ? 1 : 0)
                    }
                }
            }
        }
        guard let cstr else { return nil }
        defer { nn_string_free(cstr) }
        let json = String(cString: cstr)
        return try? JSONDecoder().decode(NNChannelProbeReport.self, from: Data(json.utf8))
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

/// 对应 Rust `NnCaptureSpecC`（`PROTOCOL_MINOR >= 2` 确认式 Host 采集规格）。
public struct NNHostCaptureSpec: Equatable, Sendable {
    public let captureId: UInt64
    public let scopeKind: NNShareScopeKind
    public let targetId: UInt64
    public let codec: NNVideoCodec
    public let colorSpace: NNVideoColorSpace
    public let maxWidth: UInt32
    public let maxHeight: UInt32
    public let maxFps: UInt32
    public let maxBitrateMbps: UInt32
    public let showRemoteCursor: Bool

    public init(
        captureId: UInt64,
        scopeKind: NNShareScopeKind,
        targetId: UInt64,
        codec: NNVideoCodec,
        colorSpace: NNVideoColorSpace,
        maxWidth: UInt32,
        maxHeight: UInt32,
        maxFps: UInt32,
        maxBitrateMbps: UInt32,
        showRemoteCursor: Bool
    ) {
        self.captureId = captureId
        self.scopeKind = scopeKind
        self.targetId = targetId
        self.codec = codec
        self.colorSpace = colorSpace
        self.maxWidth = maxWidth
        self.maxHeight = maxHeight
        self.maxFps = maxFps
        self.maxBitrateMbps = maxBitrateMbps
        self.showRemoteCursor = showRemoteCursor
    }
}

/// 对应 Rust `NnTargetDisplayStateC`（目标显示器当前 HDR 与参考白点状态）。
public struct NNTargetDisplayState: Equatable, Sendable {
    public let hdrActive: Bool
    public let sdrWhiteNits: UInt16
    public let maxLuminanceNits: UInt16

    public init(hdrActive: Bool = false, sdrWhiteNits: UInt16 = 203, maxLuminanceNits: UInt16 = 0) {
        self.hdrActive = hdrActive
        self.sdrWhiteNits = sdrWhiteNits
        self.maxLuminanceNits = maxLuminanceNits
    }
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
    // C-ABI v2 确认式高规格 Host 回调（PROTOCOL_MINOR >= 2）
    func hostPrepareCapture(_ spec: NNHostCaptureSpec) -> Bool
    func hostCancelPreparedCapture(captureId: UInt64)
    func hostActivateCapture(_ spec: NNHostCaptureSpec)
    func hostDidUpdateTargetBitrate(captureId: UInt64, bitrateBps: UInt32, fecRedundancyPct: UInt8)
    func hostQueryDisplayState(scopeKind: NNShareScopeKind, targetId: UInt64) -> NNTargetDisplayState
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
    func hostPrepareCapture(_ spec: NNHostCaptureSpec) -> Bool { true }
    func hostCancelPreparedCapture(captureId: UInt64) {}
    func hostActivateCapture(_ spec: NNHostCaptureSpec) {
        hostDidReceiveSubscribe(
            windowEpoch: spec.captureId,
            scopeKind: spec.scopeKind,
            targetId: spec.targetId,
            codec: spec.codec
        )
    }
    func hostDidUpdateTargetBitrate(captureId: UInt64, bitrateBps: UInt32, fecRedundancyPct: UInt8) {
        hostDidUpdateBitrateTarget(bitrateBps: bitrateBps, fecRedundancyPct: fecRedundancyPct)
    }
    func hostQueryDisplayState(scopeKind: NNShareScopeKind, targetId: UInt64) -> NNTargetDisplayState {
        NNTargetDisplayState()
    }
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
        capabilities: NNCodecCapabilities? = nil,
        confirmedV2: Bool = false,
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

        let capsJson = capabilities?.toJsonString()
        let useV2 = confirmedV2 && nn_has_v2_abi() && capsJson != nil
        var v2Cbs = NnHostVideoCallbacksV2(
            user_ctx: retained.toOpaque(),
            prepare_capture: { ctx, specPtr in
                guard let ctx, let specPtr,
                      let spec = NNHostBridge.decodeCaptureSpec(specPtr.pointee) else { return -1 }
                let me = Unmanaged<NNHostBridge>.fromOpaque(ctx).takeUnretainedValue()
                guard let del = me.delegate else { return -1 }
                return del.hostPrepareCapture(spec) ? 0 : -1
            },
            cancel_prepared_capture: { ctx, captureId in
                guard let ctx else { return }
                let me = Unmanaged<NNHostBridge>.fromOpaque(ctx).takeUnretainedValue()
                me.delegate?.hostCancelPreparedCapture(captureId: captureId)
            },
            activate_capture: { ctx, specPtr in
                guard let ctx, let specPtr,
                      let spec = NNHostBridge.decodeCaptureSpec(specPtr.pointee) else { return }
                let me = Unmanaged<NNHostBridge>.fromOpaque(ctx).takeUnretainedValue()
                me.delegate?.hostActivateCapture(spec)
            },
            on_target_bitrate: { ctx, captureId, bitrateBps, fecPct in
                guard let ctx else { return }
                let me = Unmanaged<NNHostBridge>.fromOpaque(ctx).takeUnretainedValue()
                me.delegate?.hostDidUpdateTargetBitrate(
                    captureId: captureId,
                    bitrateBps: bitrateBps,
                    fecRedundancyPct: fecPct
                )
            },
            query_display_state: { ctx, scopeKindRaw, targetId, outPtr in
                guard let ctx, let outPtr,
                      let kind = NNShareScopeKind(rawValue: scopeKindRaw) else { return }
                let me = Unmanaged<NNHostBridge>.fromOpaque(ctx).takeUnretainedValue()
                let st = me.delegate?.hostQueryDisplayState(scopeKind: kind, targetId: targetId)
                    ?? NNTargetDisplayState()
                outPtr.pointee = NnTargetDisplayStateC(
                    hdr_active: st.hdrActive,
                    sdr_white_nits: st.sdrWhiteNits,
                    max_luminance_nits: st.maxLuminanceNits
                )
            }
        )

        let started: OpaquePointer? = dataDir.withCString { dirPtr in
            if useV2, let capsJson {
                return capsJson.withCString { capsPtr in
                    if let relay = relayUrl, !relay.isEmpty {
                        return relay.withCString { relayPtr in
                            nn_host_start_v2(runtime.raw, dirPtr, policy.rawValue, relayPtr, udpPort, capsPtr, cbs, &v2Cbs)
                        }
                    } else {
                        return nn_host_start_v2(runtime.raw, dirPtr, policy.rawValue, nil, udpPort, capsPtr, cbs, &v2Cbs)
                    }
                }
            } else if let relay = relayUrl, !relay.isEmpty {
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

    private static func decodeCaptureSpec(_ raw: NnCaptureSpecC) -> NNHostCaptureSpec? {
        guard let kind = NNShareScopeKind(rawValue: raw.scope_kind),
              let codec = NNVideoCodec(rawValue: raw.codec) else { return nil }
        let color = NNVideoColorSpace(rawValue: raw.color_space) ?? .sdrBt709
        return NNHostCaptureSpec(
            captureId: raw.capture_id,
            scopeKind: kind,
            targetId: raw.target_id,
            codec: codec,
            colorSpace: color,
            maxWidth: raw.max_width,
            maxHeight: raw.max_height,
            maxFps: raw.max_fps,
            maxBitrateMbps: raw.max_bitrate_mbps,
            showRemoteCursor: raw.show_remote_cursor
        )
    }

    /// 通知 `nn-core` 目标显示器系统 HDR 开关或 SDR 白点已变更（触发门控定向推送或原子热切）。
    @discardableResult
    public func notifyDisplayColorChange(
        scopeKind: NNShareScopeKind,
        targetId: UInt64,
        state: NNTargetDisplayState
    ) -> Bool {
        guard let raw, nn_has_v2_abi() else { return false }
        return nn_host_notify_display_color_change_v1(
            raw,
            scopeKind.rawValue,
            targetId,
            state.hdrActive,
            state.sdrWhiteNits,
            state.maxLuminanceNits
        ) == 0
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
    public let connectionID = UUID()
    private let runtime: NNRuntime
    // Each call holds a strong reference while using Rust. A disconnect closes admission
    // immediately, but does not destroy an in-flight RPC or free its callback context.
    private final class Handle {
        let pointer: OpaquePointer
        let owner: Unmanaged<NNControllerBridge>

        init(_ pointer: OpaquePointer, _ owner: Unmanaged<NNControllerBridge>) {
            self.pointer = pointer
            self.owner = owner
        }

        deinit {
            nn_controller_disconnect(pointer)
            owner.release()
        }
    }

    private let lock = NSLock()
    private var handle: Handle?
    private func borrow() -> Handle? { lock.withLock { handle } }
    private let onVideoFrame: (NNReceivedVideoFrame) -> Void
    private let onClipboardText: ((String) -> Void)?
    private let onCursorShape: ((NNCursorShape, Bool, Bool) -> Void)?
    private var onAudioPcm: ((UInt64, UInt32, UInt8, UnsafePointer<Int16>, Int) -> Void)?
    private var onFileReceived: ((NNReceivedFileInfo) -> Void)?

    private func makeCallbacks(retained: Unmanaged<NNControllerBridge>) -> NnControllerCallbacksC {
        NnControllerCallbacksC(
            user_ctx: retained.toOpaque(),
            on_video_frame: { ctx, hdrPtr, dataPtr, len in
                guard let ctx, let hdrPtr, let dataPtr, len > 0 else { return }
                let h = hdrPtr.pointee
                guard let codec = NNVideoCodec(rawValue: h.codec),
                      let kind = NNFrameKind(rawValue: h.kind) else { return }
                let copied = Data(bytes: dataPtr, count: len)
                let me = Unmanaged<NNControllerBridge>.fromOpaque(ctx).takeUnretainedValue()
                let frame = NNReceivedVideoFrame(
                    connectionID: me.connectionID,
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
        capabilities: NNCodecCapabilities? = nil,
        onVideoFrame: @escaping (NNReceivedVideoFrame) -> Void,
        onClipboardText: ((String) -> Void)? = nil,
        onCursorShape: ((NNCursorShape, Bool, Bool) -> Void)? = nil
    ) {
        self.runtime = runtime
        self.onVideoFrame = onVideoFrame
        self.onClipboardText = onClipboardText
        self.onCursorShape = onCursorShape

        let retained = Unmanaged.passRetained(self)
        let cbs = makeCallbacks(retained: retained)
        let capsJson = capabilities?.toJsonString()
        let useV2 = nn_has_v2_abi() && capsJson != nil

        let connected: OpaquePointer? = dataDir.withCString { dirPtr in
            ticket.withCString { ticketPtr in
                clientLabel.withCString { labelPtr in
                    if useV2, let capsJson {
                        return capsJson.withCString { capsPtr in
                            if let relay = relayUrl, !relay.isEmpty {
                                return relay.withCString { relayPtr in
                                    nn_controller_connect_ticket_v2(
                                        runtime.raw, dirPtr, policy.rawValue, relayPtr,
                                        ticketPtr, labelPtr, capsPtr, cbs
                                    )
                                }
                            } else {
                                return nn_controller_connect_ticket_v2(
                                    runtime.raw, dirPtr, policy.rawValue, nil,
                                    ticketPtr, labelPtr, capsPtr, cbs
                                )
                            }
                        }
                    } else if let relay = relayUrl, !relay.isEmpty {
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
            return nil
        }
        self.handle = Handle(handle, retained)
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
        capabilities: NNCodecCapabilities? = nil,
        onVideoFrame: @escaping (NNReceivedVideoFrame) -> Void,
        onClipboardText: ((String) -> Void)? = nil,
        onCursorShape: ((NNCursorShape, Bool, Bool) -> Void)? = nil
    ) {
        self.runtime = runtime
        self.onVideoFrame = onVideoFrame
        self.onClipboardText = onClipboardText
        self.onCursorShape = onCursorShape

        let retained = Unmanaged.passRetained(self)
        let cbs = makeCallbacks(retained: retained)
        let capsJson = capabilities?.toJsonString()
        let useV2 = nn_has_v2_abi() && capsJson != nil

        let connected: OpaquePointer? = dataDir.withCString { dirPtr in
            persistedHostId.withCString { hostPtr in
                clientLabel.withCString { labelPtr in
                    if useV2, let capsJson {
                        return capsJson.withCString { capsPtr in
                            if let relay = relayUrl, !relay.isEmpty {
                                return relay.withCString { relayPtr in
                                    nn_controller_connect_persisted_v2(
                                        runtime.raw, dirPtr, policy.rawValue, relayPtr,
                                        hostPtr, labelPtr, capsPtr, cbs
                                    )
                                }
                            } else {
                                return nn_controller_connect_persisted_v2(
                                    runtime.raw, dirPtr, policy.rawValue, nil,
                                    hostPtr, labelPtr, capsPtr, cbs
                                )
                            }
                        }
                    } else if let relay = relayUrl, !relay.isEmpty {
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
            return nil
        }
        self.handle = Handle(handle, retained)
    }

    public var sessionEpoch: UInt64 {
        guard let lease = borrow() else { return 0 }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        return nn_controller_session_epoch(raw)
    }

    public func videoStatus(windowEpoch: UInt64) -> NNVideoStatus? {
        guard let lease = borrow() else { return nil }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        guard let json = nn_video_status_if_available(raw, windowEpoch) else { return nil }
        defer { nn_string_free(json) }
        return try? JSONDecoder().decode(NNVideoStatus.self, from: Data(String(cString: json).utf8))
    }

    public func paths() -> [NNPathSnapshot] {
        guard let lease = borrow() else { return [] }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        guard let cstr = nn_controller_paths_json(raw) else { return [] }
        defer { nn_string_free(cstr) }
        let json = String(cString: cstr)
        return (try? JSONDecoder().decode([NNPathSnapshot].self, from: Data(json.utf8))) ?? []
    }

    public func listWindows() -> [NNRemoteWindowInfo] {
        guard let lease = borrow() else { return [] }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        guard let cstr = nn_controller_list_windows_json(raw) else { return [] }
        defer { nn_string_free(cstr) }
        let json = String(cString: cstr)
        return (try? JSONDecoder().decode([NNRemoteWindowInfo].self, from: Data(json.utf8))) ?? []
    }

    public func subscribe(
        scopeKind: NNShareScopeKind,
        targetId: UInt64,
        preferredCodec: NNVideoCodec? = nil
    ) -> (windowEpoch: UInt64, geometryEpoch: UInt64, codec: NNVideoCodec)? {
        guard let lease = borrow() else { return nil }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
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
        guard let lease = borrow() else { return false }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        return nn_controller_unsubscribe_target(raw, windowEpoch) == 0
    }

    @discardableResult
    public func requestResize(requestId: UInt64, windowEpoch: UInt64, logicalW: UInt32, logicalH: UInt32) -> Bool {
        guard let lease = borrow() else { return false }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        return nn_controller_request_resize(raw, requestId, windowEpoch, logicalW, logicalH) == 0
    }

    @discardableResult
    public func requestKeyFrame(windowEpoch: UInt64, dueToCongestion: Bool = false) -> Bool {
        guard let lease = borrow() else { return false }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        return nn_controller_request_keyframe(raw, windowEpoch, dueToCongestion) == 0
    }

    @discardableResult
    public func acquireInputLease(ttlMs: UInt64 = 5000) -> Bool {
        guard let lease = borrow() else { return false }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        return nn_controller_acquire_input_lease(raw, ttlMs) == 0
    }

    @discardableResult
    public func sendInput(_ event: NNInputEvent) -> Bool {
        guard let lease = borrow() else { return false }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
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
        guard let lease = borrow() else { return false }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        return text.withCString { nn_controller_send_clipboard_text(raw, $0) == 0 }
    }

    public func setAudioHandler(_ handler: ((UInt64, UInt32, UInt8, UnsafePointer<Int16>, Int) -> Void)?) {
        lock.withLock { self.onAudioPcm = handler }
        guard let lease = borrow() else { return }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        let retained = lease.owner
        if handler == nil {
            nn_controller_set_audio_callback(raw, nil, nil)
        } else {
            nn_controller_set_audio_callback(raw, retained.toOpaque()) { ctx, pts, sr, ch, ptr, count in
                guard let ctx, let ptr, count > 0 else { return }
                let me = Unmanaged<NNControllerBridge>.fromOpaque(ctx).takeUnretainedValue()
                let callback = me.lock.withLock { me.onAudioPcm }
                callback?(pts, sr, ch, ptr, count)
            }
        }
    }

    public func setFileReceivedHandler(_ handler: ((NNReceivedFileInfo) -> Void)?) {
        lock.withLock { self.onFileReceived = handler }
        guard let lease = borrow() else { return }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        let retained = lease.owner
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
                let callback = me.lock.withLock { me.onFileReceived }
                callback?(info)
            }
        }
    }

    @discardableResult
    public func sendFile(path: String) -> Bool {
        guard let lease = borrow() else { return false }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        return path.withCString { nn_controller_send_file(raw, $0) == 0 }
    }

    public var isAlive: Bool {
        guard let lease = borrow() else { return false }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        return nn_controller_is_alive(raw)
    }

    public func networkDiagnostics() -> NNNatDiagnostics? {
        guard let lease = borrow() else { return nil }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        guard let cstr = nn_controller_network_diagnostics_json(raw) else { return nil }
        defer { nn_string_free(cstr) }
        guard let data = String(cString: cstr).data(using: .utf8) else { return nil }
        return try? JSONDecoder().decode(NNNatDiagnostics.self, from: data)
    }

    /// 采集主控端实时网速、延迟、丢包率与 BBR3 带宽遥测快照（供 Parsec 风格实时性能看板）。
    public func telemetry() -> NNSessionTelemetry? {
        guard let lease = borrow() else { return nil }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        guard let cstr = nn_controller_telemetry_json(raw) else { return nil }
        defer { nn_string_free(cstr) }
        guard let data = String(cString: cstr).data(using: .utf8) else { return nil }
        return try? JSONDecoder().decode(NNSessionTelemetry.self, from: data)
    }

    /// 查询远端显示器 DPI 缩放倍率及支持档位（仅 Windows 被控端返回 `supported == true`）。
    public func getDisplayScale(displayIndex: UInt32 = 0) -> NNDisplayScaleInfo? {
        guard let lease = borrow() else { return nil }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        guard let cstr = nn_controller_get_display_scale_json(raw, displayIndex) else { return nil }
        defer { nn_string_free(cstr) }
        guard let data = String(cString: cstr).data(using: .utf8) else { return nil }
        return try? JSONDecoder().decode(NNDisplayScaleInfo.self, from: data)
    }

    /// 实时调整远端 Windows 显示器 DPI 缩放倍率（如 100 / 125 / 150 / 175 / 200），无需注销。
    public func setDisplayScale(displayIndex: UInt32 = 0, scalePct: UInt32) -> NNDisplayScaleInfo? {
        guard let lease = borrow() else { return nil }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        guard let cstr = nn_controller_set_display_scale_json(raw, displayIndex, scalePct) else { return nil }
        defer { nn_string_free(cstr) }
        guard let data = String(cString: cstr).data(using: .utf8) else { return nil }
        return try? JSONDecoder().decode(NNDisplayScaleInfo.self, from: data)
    }

    /// 查询远端 Host 显示器可用分辨率列表与当前分辨率（Windows & macOS 原生支持）。
    public func getDisplayModes(displayIndex: UInt32 = 0) -> NNDisplayModesInfo? {
        guard let lease = borrow() else { return nil }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        guard let cstr = nn_controller_get_display_modes_json(raw, displayIndex) else { return nil }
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
        guard let lease = borrow() else { return nil }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        guard let cstr = nn_controller_set_display_mode_json(
            raw, displayIndex, width, height, refreshHz, restoreOnDisconnect
        ) else { return nil }
        defer { nn_string_free(cstr) }
        guard let data = String(cString: cstr).data(using: .utf8) else { return nil }
        return try? JSONDecoder().decode(NNDisplayModesInfo.self, from: data)
    }

    /// 实时下发帧率上限、最大码率上限（Mbps，0=自动 ABR）、HDR/4:4:4 与光标显示模式。
    @discardableResult
    public func setStreamPreferences(_ prefs: NNStreamPreferences) -> Bool {
        guard let lease = borrow() else { return false }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        if nn_has_v2_abi() {
            return nn_controller_set_stream_prefs_v2(
                raw,
                prefs.maxFps,
                prefs.maxBitrateMbps,
                prefs.showRemoteCursor,
                prefs.prefer444,
                prefs.preferHdr
            ) == 0
        }
        if prefs.prefer444 || prefs.preferHdr {
            return false
        }
        return nn_controller_set_stream_prefs(raw, prefs.maxFps, prefs.maxBitrateMbps, prefs.showRemoteCursor) == 0
    }

    /// RD-056: 同一活跃 window_epoch / codec_config_gen 连续 2 个 IDR 异步硬解失败时，按 VIEW 权限上报排除降级。
    @discardableResult
    public func reportDecodeFailure(
        windowEpoch: UInt64,
        failedConfigGen: UInt32,
        failedCodec: NNVideoCodec
    ) -> Bool {
        guard let lease = borrow() else { return false }
        defer { withExtendedLifetime(lease) {} }
        let raw = lease.pointer
        if nn_has_v2_abi() {
            return nn_controller_report_decode_failure_v1(
                raw,
                windowEpoch,
                failedConfigGen,
                failedCodec.rawValue
            ) == 0
        }
        return nn_controller_request_keyframe(raw, windowEpoch, false) == 0
    }

    public func disconnect() {
        let old = lock.withLock {
            let current = handle
            handle = nil
            return current
        }
        withExtendedLifetime(old) {}
    }

    deinit {
        disconnect()
    }
}
