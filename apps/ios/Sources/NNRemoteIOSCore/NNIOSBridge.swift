import Foundation
import CNNCore

public enum NNIOSNetworkPolicy: UInt8, CaseIterable, Identifiable, Sendable {
    case publicP2P = 5
    case lanAndTailnet = 2
    case tailnetOnly = 1
    case allowSelfHostedWan = 3

    public var id: UInt8 { rawValue }

    public var displayName: String {
        switch self {
        case .publicP2P: return "自动公网打洞（推荐 · 免配置）"
        case .lanAndTailnet: return "仅局域网 + Tailscale"
        case .tailnetOnly: return "仅系统 Tailscale"
        case .allowSelfHostedWan: return "自建公网中继"
        }
    }
}

public enum NNIOSVideoCodec: UInt8 {
    case h264_8Bit = 1
    case hevc8BitMain = 2
}

public enum NNIOSCursorShape: UInt8 {
    case arrow = 1
    case iBeam = 2
    case pointer = 3
    case resizeEW = 4
    case resizeNS = 5
    case crosshair = 6
}

public struct NNIOSKnownHost: Codable, Identifiable, Equatable {
    public var id: String { host_id }
    public let host_id: String
    public let label: String
    public let direct_addrs: [String]
    public let relay_urls: [String]
    public let paired_at_unix_s: UInt64
}

public struct NNIOSPathInfo: Codable, Equatable {
    public let remote_addr: String
    public let is_selected: Bool
    public let is_direct_ip: Bool
    public let is_relay: Bool
    public let rtt_ms: Double
}

public struct NNIOSDisplayScaleInfo: Codable, Equatable, Sendable {
    public let display_index: UInt32
    public let supported: Bool
    public let current_scale_pct: UInt32
    public let recommended_scale_pct: UInt32
    public let supported_scales_pct: [UInt32]
}

public struct NNIOSDisplayMode: Codable, Equatable, Hashable, Sendable {
    public let width: UInt32
    public let height: UInt32
    public let refresh_hz: UInt32
}

public struct NNIOSDisplayModesInfo: Codable, Equatable, Sendable {
    public let display_index: UInt32
    public let supported: Bool
    public let current_width: UInt32
    public let current_height: UInt32
    public let current_refresh_hz: UInt32
    public let native_width: UInt32
    public let native_height: UInt32
    public let modes: [NNIOSDisplayMode]
}

public struct NNIOSRemoteWindow: Codable, Identifiable, Equatable {
    public struct Rect: Codable, Equatable {
        public let x: Int32
        public let y: Int32
        public let width: UInt32
        public let height: UInt32
    }
    public var id: UInt64 { window_id }
    public let window_id: UInt64
    public let window_epoch: UInt64
    public let app_pid: UInt32
    public let title: String
    public let logical_rect: Rect
    public let backing_scale: Float
    public let minimized: Bool
    public let protected_content: Bool
}

public struct NNIOSVideoFrame {
    public let windowEpoch: UInt64
    public let ptsUs: UInt64
    public let codec: NNIOSVideoCodec
    public let isIdr: Bool
    public let codedWidth: UInt16
    public let codedHeight: UInt16
    public let visibleWidth: UInt16
    public let visibleHeight: UInt16
    public let data: Data
}

public struct NNIOSInputEvent {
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
        geometryEpoch: UInt64 = 1,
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

// The handle contains an immutable Arc<Runtime>. Connection jobs retain this owner
// until their last FFI call, so deinit cannot free it while a handshake is running.
public final class NNIOSRuntime: @unchecked Sendable {
    fileprivate let raw: OpaquePointer

    public init?() {
        guard let ptr = nn_runtime_create() else { return nil }
        self.raw = ptr
    }

    public static func loadKnownHosts(dataDir: String) -> [NNIOSKnownHost] {
        guard let cstr = dataDir.withCString({ nn_known_hosts_json($0) }) else { return [] }
        defer { nn_string_free(cstr) }
        guard let data = String(cString: cstr).data(using: .utf8) else { return [] }
        return (try? JSONDecoder().decode([NNIOSKnownHost].self, from: data)) ?? []
    }

    deinit {
        nn_runtime_destroy(raw)
    }
}

/// iOS 控制端连接桥接器（直连 `nn-core` C-ABI，支持一次性票据配对、免票据重连、多窗口与剪贴板）。
public final class NNIOSControllerBridge: @unchecked Sendable {
    private var handle: OpaquePointer?
    private var retainedCtx: UnsafeMutableRawPointer?

    private final class CallbackBox {
        let onVideo: (NNIOSVideoFrame) -> Void
        let onClipboard: (String) -> Void
        let onCursor: (NNIOSCursorShape, Bool, Bool) -> Void

        init(
            onVideo: @escaping (NNIOSVideoFrame) -> Void,
            onClipboard: @escaping (String) -> Void,
            onCursor: @escaping (NNIOSCursorShape, Bool, Bool) -> Void
        ) {
            self.onVideo = onVideo
            self.onClipboard = onClipboard
            self.onCursor = onCursor
        }
    }

    public init?(
        runtime: NNIOSRuntime,
        dataDir: String,
        policy: NNIOSNetworkPolicy,
        relayUrl: String?,
        ticket: String,
        clientLabel: String,
        supportHevc8Bit: Bool,
        onVideoFrame: @escaping (NNIOSVideoFrame) -> Void,
        onClipboardText: @escaping (String) -> Void = { _ in },
        onCursorShape: @escaping (NNIOSCursorShape, Bool, Bool) -> Void = { _, _, _ in }
    ) {
        let box = CallbackBox(onVideo: onVideoFrame, onClipboard: onClipboardText, onCursor: onCursorShape)
        let ctx = Unmanaged.passRetained(box).toOpaque()
        let cbs = Self.makeCallbacks(ctx: ctx)

        let raw: OpaquePointer? = dataDir.withCString { dirPtr in
            ticket.withCString { ticketPtr in
                clientLabel.withCString { labelPtr in
                    if let relayUrl, !relayUrl.isEmpty {
                        return relayUrl.withCString { relayPtr in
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
        guard let raw else {
            Unmanaged<CallbackBox>.fromOpaque(ctx).release()
            return nil
        }
        self.handle = raw
        self.retainedCtx = ctx
    }

    public init?(
        runtime: NNIOSRuntime,
        dataDir: String,
        policy: NNIOSNetworkPolicy,
        relayUrl: String?,
        persistedHostId: String,
        clientLabel: String,
        supportHevc8Bit: Bool,
        onVideoFrame: @escaping (NNIOSVideoFrame) -> Void,
        onClipboardText: @escaping (String) -> Void = { _ in },
        onCursorShape: @escaping (NNIOSCursorShape, Bool, Bool) -> Void = { _, _, _ in }
    ) {
        let box = CallbackBox(onVideo: onVideoFrame, onClipboard: onClipboardText, onCursor: onCursorShape)
        let ctx = Unmanaged.passRetained(box).toOpaque()
        let cbs = Self.makeCallbacks(ctx: ctx)

        let raw: OpaquePointer? = dataDir.withCString { dirPtr in
            persistedHostId.withCString { hostPtr in
                clientLabel.withCString { labelPtr in
                    if let relayUrl, !relayUrl.isEmpty {
                        return relayUrl.withCString { relayPtr in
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
        guard let raw else {
            Unmanaged<CallbackBox>.fromOpaque(ctx).release()
            return nil
        }
        self.handle = raw
        self.retainedCtx = ctx
    }

    private static func makeCallbacks(ctx: UnsafeMutableRawPointer) -> NnControllerCallbacksC {
        NnControllerCallbacksC(
            user_ctx: ctx,
            on_video_frame: { userCtx, hdrPtr, dataPtr, dataLen in
                guard let userCtx, let hdrPtr, let dataPtr, dataLen > 0 else { return }
                let box = Unmanaged<CallbackBox>.fromOpaque(userCtx).takeUnretainedValue()
                let h = hdrPtr.pointee
                let codec = NNIOSVideoCodec(rawValue: h.codec) ?? .h264_8Bit
                let payload = Data(bytes: dataPtr, count: dataLen)
                box.onVideo(NNIOSVideoFrame(
                    windowEpoch: h.window_epoch,
                    ptsUs: h.pts_us,
                    codec: codec,
                    isIdr: h.kind == 1,
                    codedWidth: h.coded_width,
                    codedHeight: h.coded_height,
                    visibleWidth: h.visible_width,
                    visibleHeight: h.visible_height,
                    data: payload
                ))
            },
            on_clipboard_text: { userCtx, textPtr in
                guard let userCtx, let textPtr else { return }
                let box = Unmanaged<CallbackBox>.fromOpaque(userCtx).takeUnretainedValue()
                box.onClipboard(String(cString: textPtr))
            },
            on_cursor_shape: { userCtx, code, visible, inVideo in
                guard let userCtx else { return }
                let box = Unmanaged<CallbackBox>.fromOpaque(userCtx).takeUnretainedValue()
                let shape = NNIOSCursorShape(rawValue: code) ?? .arrow
                box.onCursor(shape, visible, inVideo)
            }
        )
    }

    public func listWindows() -> [NNIOSRemoteWindow] {
        guard let handle, let cstr = nn_controller_list_windows_json(handle) else { return [] }
        defer { nn_string_free(cstr) }
        guard let data = String(cString: cstr).data(using: .utf8) else { return [] }
        return (try? JSONDecoder().decode([NNIOSRemoteWindow].self, from: data)) ?? []
    }

    public func paths() -> [NNIOSPathInfo] {
        guard let handle, let cstr = nn_controller_paths_json(handle) else { return [] }
        defer { nn_string_free(cstr) }
        guard let data = String(cString: cstr).data(using: .utf8) else { return [] }
        return (try? JSONDecoder().decode([NNIOSPathInfo].self, from: data)) ?? []
    }

    public func getDisplayScale(displayIndex: UInt32 = 0) -> NNIOSDisplayScaleInfo? {
        guard let handle, let cstr = nn_controller_get_display_scale_json(handle, displayIndex) else { return nil }
        defer { nn_string_free(cstr) }
        guard let data = String(cString: cstr).data(using: .utf8) else { return nil }
        return try? JSONDecoder().decode(NNIOSDisplayScaleInfo.self, from: data)
    }

    public func setDisplayScale(displayIndex: UInt32 = 0, scalePct: UInt32) -> NNIOSDisplayScaleInfo? {
        guard let handle, let cstr = nn_controller_set_display_scale_json(handle, displayIndex, scalePct) else { return nil }
        defer { nn_string_free(cstr) }
        guard let data = String(cString: cstr).data(using: .utf8) else { return nil }
        return try? JSONDecoder().decode(NNIOSDisplayScaleInfo.self, from: data)
    }

    public func getDisplayModes(displayIndex: UInt32 = 0) -> NNIOSDisplayModesInfo? {
        guard let handle, let cstr = nn_controller_get_display_modes_json(handle, displayIndex) else { return nil }
        defer { nn_string_free(cstr) }
        guard let data = String(cString: cstr).data(using: .utf8) else { return nil }
        return try? JSONDecoder().decode(NNIOSDisplayModesInfo.self, from: data)
    }

    public func setDisplayMode(
        displayIndex: UInt32 = 0,
        width: UInt32,
        height: UInt32,
        refreshHz: UInt32 = 60,
        restoreOnDisconnect: Bool = true
    ) -> NNIOSDisplayModesInfo? {
        guard let handle, let cstr = nn_controller_set_display_mode_json(
            handle, displayIndex, width, height, refreshHz, restoreOnDisconnect
        ) else { return nil }
        defer { nn_string_free(cstr) }
        guard let data = String(cString: cstr).data(using: .utf8) else { return nil }
        return try? JSONDecoder().decode(NNIOSDisplayModesInfo.self, from: data)
    }

    @discardableResult
    public func setStreamPreferences(maxFps: UInt32 = 60, maxBitrateMbps: UInt32 = 0, showRemoteCursor: Bool = false) -> Bool {
        guard let handle else { return false }
        return nn_controller_set_stream_prefs(handle, maxFps, maxBitrateMbps, showRemoteCursor) == 0
    }

    public func subscribe(isDisplay: Bool, targetId: UInt64, preferHevc: Bool = true) -> (windowEpoch: UInt64, geometryEpoch: UInt64, codec: NNIOSVideoCodec)? {
        guard let handle else { return nil }
        var wEpoch: UInt64 = 0
        var gEpoch: UInt64 = 0
        var outCodec: UInt8 = 0
        let scopeKind: UInt8 = isDisplay ? UInt8(NN_SCOPE_DISPLAY) : UInt8(NN_SCOPE_SINGLE_WINDOW)
        let pref: UInt8 = preferHevc ? NNIOSVideoCodec.hevc8BitMain.rawValue : NNIOSVideoCodec.h264_8Bit.rawValue
        let rc = nn_controller_subscribe_target(handle, scopeKind, targetId, pref, &wEpoch, &gEpoch, &outCodec)
        guard rc == 0 else { return nil }
        return (wEpoch, gEpoch, NNIOSVideoCodec(rawValue: outCodec) ?? .h264_8Bit)
    }

    public func unsubscribe(windowEpoch: UInt64) {
        guard let handle else { return }
        _ = nn_controller_unsubscribe_target(handle, windowEpoch)
    }

    public func acquireInputLease(ttlMs: UInt64 = 30_000) -> Bool {
        guard let handle else { return false }
        return nn_controller_acquire_input_lease(handle, ttlMs) == 0
    }

    public func requestKeyFrame(windowEpoch: UInt64) {
        guard let handle else { return }
        _ = nn_controller_request_keyframe(handle, windowEpoch, false)
    }

    public func sendClipboardText(_ text: String) {
        guard let handle else { return }
        _ = text.withCString { nn_controller_send_clipboard_text(handle, $0) }
    }

    public func sendInput(_ ev: NNIOSInputEvent) {
        guard let handle else { return }
        var cEv = NnInputEventC(
            window_epoch: ev.windowEpoch,
            geometry_epoch: ev.geometryEpoch,
            input_seq: ev.inputSeq,
            action_kind: ev.actionKind,
            button: ev.button,
            scancode: ev.scancode,
            norm_x: ev.normX,
            norm_y: ev.normY,
            delta_x: ev.deltaX,
            delta_y: ev.deltaY,
            utf8_text: nil
        )
        if let txt = ev.utf8Text {
            txt.withCString { ptr in
                cEv.utf8_text = ptr
                _ = nn_controller_send_input(handle, &cEv)
            }
        } else {
            _ = nn_controller_send_input(handle, &cEv)
        }
    }

    public func disconnect() {
        if let h = handle {
            nn_controller_disconnect(h)
            handle = nil
        }
        if let ctx = retainedCtx {
            Unmanaged<CallbackBox>.fromOpaque(ctx).release()
            retainedCtx = nil
        }
    }

    deinit {
        disconnect()
    }
}
