import AppKit
import Foundation
import SwiftUI
import NNRemoteCore

/// Parsec 风格主控端性能看板显示样式（支持紧凑胶囊 / 详细面板 / 隐藏）。
public enum NNStatsOverlayMode: String, CaseIterable, Identifiable, Sendable {
    case compact = "compact"
    case detailed = "detailed"
    case off = "off"

    public var id: String { rawValue }

    public func nextMode() -> NNStatsOverlayMode {
        switch self {
        case .compact: return .detailed
        case .detailed: return .off
        case .off: return .compact
        }
    }
}

/// 性能看板锚定方位（默认顶部居中，对标 Parsec）。
public enum NNStatsOverlayPosition: String, CaseIterable, Identifiable, Sendable {
    case topLeft = "top_left"
    case topCenter = "top_center"
    case topRight = "top_right"
    case bottomLeft = "bottom_left"
    case bottomRight = "bottom_right"

    public var id: String { rawValue }

    var swiftUIAlignment: Alignment {
        switch self {
        case .topLeft: return .topLeading
        case .topCenter: return .top
        case .topRight: return .topTrailing
        case .bottomLeft: return .bottomLeading
        case .bottomRight: return .bottomTrailing
        }
    }
}

/// 实时格式化带宽速度（bps -> Mbps / Kbps）。
func formatBitrateBps(_ bps: UInt64) -> String {
    if bps >= 1_000_000 {
        return String(format: "%.1f Mbps", Double(bps) / 1_000_000.0)
    } else if bps >= 1_000 {
        return String(format: "%.0f Kbps", Double(bps) / 1_000.0)
    } else {
        return "\(bps) bps"
    }
}

/// 格式化已连入持续时长（mm:ss 或 hh:mm:ss）。
func formatDurationSecs(_ totalSecs: Int) -> String {
    let s = max(0, totalSecs)
    let h = s / 3600
    let m = (s % 3600) / 60
    let sec = s % 60
    if h > 0 {
        return String(format: "%d:%02d:%02d", h, m, sec)
    }
    return String(format: "%02d:%02d", m, sec)
}

/// 格式化字节大小为 MB / KB。
func formatByteSize(_ bytes: UInt64) -> String {
    if bytes >= 1_048_576 {
        return String(format: "%.1f MB", Double(bytes) / 1_048_576.0)
    } else if bytes >= 1024 {
        return String(format: "%.0f KB", Double(bytes) / 1024.0)
    }
    return "\(bytes) B"
}

/// 单个远端窗口的实时性能看板可观察状态。
@MainActor
final class RemoteWindowStatsModel: ObservableObject {
    @Published var mode: NNStatsOverlayMode = .compact
    @Published var position: NNStatsOverlayPosition = .topCenter
    @Published var opacity: Double = 0.80

    @Published var isRelay: Bool = false
    @Published var remoteAddr: String = ""
    @Published var rttMs: Double = 0
    @Published var downBps: UInt64 = 0
    @Published var upBps: UInt64 = 0
    @Published var lossPct: Float = 0
    @Published var bbrBandwidthBps: UInt64?
    @Published var receivedFps: Double = 0
    @Published var decodedFps: Double = 0
    @Published var presentedFps: Double?
    @Published var p95Ms: Double?
    @Published var stalls: Int = 0
    @Published var playback: NNPlaybackState = .waiting
    @Published var selectedFps: UInt32 = 60
    @Published var videoStatus: NNVideoStatus?
    @Published var decodeMs: Double = 0
    @Published var codecName: String = "H.264"
    @Published var width: UInt16 = 0
    @Published var height: UInt16 = 0
    @Published var throughputHistory: [Double] = Array(repeating: 0.0, count: 16)

    func update(telemetry: NNSessionTelemetry?, media: VideoTimeline.Sample) {
        if let t = telemetry {
            isRelay = t.is_relay
            remoteAddr = t.remote_addr
            rttMs = t.rtt_ms
            downBps = max(t.rx_bps, media.videoBps)
            upBps = t.tx_bps
            lossPct = t.loss_pct
            bbrBandwidthBps = t.bbr_bandwidth_bps
        } else {
            downBps = media.videoBps
        }
        receivedFps = media.receivedFps
        decodedFps = media.decodedFps
        presentedFps = media.presentedFps
        p95Ms = media.p95Ms
        stalls = media.stalls
        playback = media.state
        decodeMs = media.decodeMs
        codecName = media.codecName
        width = media.width
        height = media.height

        let mbps = Double(downBps) / 1_000_000.0
        throughputHistory.removeFirst()
        throughputHistory.append(mbps)
    }

    var transportKind: NNConnectionTransportKind {
        NNConnectionTransportKind.classify(isRelay: isRelay, remoteAddr: remoteAddr)
    }

    var healthColor: Color {
        if lossPct >= 3.0 || rttMs >= 80.0 { return .red }
        if isRelay || lossPct >= 0.5 || rttMs >= 35.0 { return .orange }
        return .green
    }
}

/// 鼠标穿透型 SwiftUI 宿主视图：透明区域 100% 透传给底层的 `MetalVideoView`，绝不拦截远控鼠标点击与移动。
final class PassThroughOverlayHostingView<Content: View>: NSHostingView<Content> {
    var interactiveRectProvider: (() -> NSRect?)?

    override func hitTest(_ point: NSPoint) -> NSView? {
        guard let hit = super.hitTest(point) else { return nil }
        // 仅当点击落在真实交互按钮上（例如 NSButton）才拦截，其余全部透传给 MetalVideoView
        var cur: NSView? = hit
        while let v = cur, v !== self {
            if v is NSControl {
                return hit
            }
            cur = v.superview
        }
        return nil
    }
}

/// Parsec 风格悬浮实时性能看板视图（紧凑胶囊 + 可展开详细数据面板 + 实时网速波形）。
struct ParsecStatsOverlayView: View {
    @ObservedObject var stats: RemoteWindowStatsModel
    @ObservedObject var i18n: NNI18n
    let onCycleMode: () -> Void
    let onHide: () -> Void

    var body: some View {
        Group {
            if stats.mode != .off {
                ZStack(alignment: stats.position.swiftUIAlignment) {
                    Color.clear
                    Group {
                        if stats.mode == .compact {
                            compactPill
                        } else {
                            detailedCard
                        }
                    }
                    .padding(12)
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .animation(.easeOut(duration: 0.16), value: stats.mode)
        .animation(.easeOut(duration: 0.18), value: stats.position)
    }

    private var playbackLabel: String {
        switch stats.playback {
        case .waiting: return i18n.t("hud.waiting")
        case .recovering: return i18n.t("hud.recovering")
        case .resubscribe: return i18n.t("hud.resubscribe")
        case .decodingError: return i18n.t("hud.decode_error")
        case .noNewFrame: return i18n.t("hud.no_new")
        case .disconnected: return i18n.t("hud.disconnected")
        case .playing:
            if let fps = stats.presentedFps {
                if stats.decodedFps >= fps * 1.35 && (stats.decodedFps - fps) >= 10 {
                    return String(format: "%.0f/%.0f fps", fps, stats.decodedFps)
                }
                return String(format: "%.0f fps", fps)
            }
            return i18n.t("hud.decoded") + String(format: " %.0f fps", stats.decodedFps)
        }
    }

    private var compactPill: some View {
        HStack(spacing: 8) {
            HStack(spacing: 5) {
                Circle()
                    .fill(stats.healthColor)
                    .frame(width: 7, height: 7)
                Text(stats.transportKind.shortLabel)
                    .font(.system(size: 11, weight: .semibold))
                Text(String(format: "%.1fms", stats.rttMs))
                    .font(.system(size: 11, weight: .medium, design: .monospaced))
                    .foregroundStyle(.white.opacity(0.92))
            }

            pillSep

            Text(playbackLabel)
                .font(.system(size: 11, weight: .semibold, design: .monospaced))
                .foregroundStyle(.white)

            pillSep

            Text("↓ \(formatBitrateBps(stats.downBps))")
                .font(.system(size: 11, weight: .semibold, design: .monospaced))
                .foregroundStyle(Color(red: 0.45, green: 0.86, blue: 1.0))

            Button(action: onCycleMode) {
                Image(systemName: "chevron.down.circle.fill")
                    .font(.system(size: 11.5))
                    .foregroundStyle(.white.opacity(0.72))
            }
            .buttonStyle(.plain)
            .help(i18n.t("hud.btn_tooltip"))
        }
        .foregroundStyle(.white)
        .padding(.horizontal, 11)
        .padding(.vertical, 5.5)
        .background(
            Capsule(style: .continuous)
                .fill(Color.black.opacity(stats.opacity))
                .overlay(
                    Capsule(style: .continuous)
                        .strokeBorder(Color.white.opacity(0.16), lineWidth: 0.75)
                )
        )
        .shadow(color: .black.opacity(0.32), radius: 8, y: 2)
    }

    private var detailedCard: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 7) {
                Circle()
                    .fill(stats.healthColor)
                    .frame(width: 7.5, height: 7.5)
                Text(i18n.transportName(stats.transportKind))
                    .font(.system(size: 11.5, weight: .semibold))
                Text(String(format: "%.1f ms", stats.rttMs))
                    .font(.system(size: 11.5, weight: .semibold, design: .monospaced))
                    .foregroundStyle(stats.healthColor)
                if !stats.remoteAddr.isEmpty {
                    Text(NNConnectionTransportKind.cleanRemoteAddr(stats.remoteAddr))
                        .font(.system(size: 10, design: .monospaced))
                        .foregroundStyle(.white.opacity(0.60))
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
                Spacer(minLength: 8)
                Button(action: onCycleMode) {
                    Image(systemName: "rectangle.compress.vertical")
                        .font(.system(size: 11))
                        .foregroundStyle(.white.opacity(0.75))
                }
                .buttonStyle(.plain)
                Button(action: onHide) {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 12))
                        .foregroundStyle(.white.opacity(0.65))
                }
                .buttonStyle(.plain)
            }

            HStack(spacing: 14) {
                metricCell(label: i18n.t("hud.down"), value: formatBitrateBps(stats.downBps), tint: Color(red: 0.45, green: 0.86, blue: 1.0))
                metricCell(label: i18n.t("hud.up"), value: formatBitrateBps(stats.upBps), tint: .white.opacity(0.9))
                metricCell(label: i18n.t("hud.decode"), value: String(format: "%.1fms", stats.decodeMs), tint: .white.opacity(0.9))
                metricCell(label: i18n.t("hud.loss"), value: String(format: "%.1f%%", stats.lossPct), tint: stats.lossPct >= 1.0 ? .orange : .white.opacity(0.85))
            }

            HStack(spacing: 14) {
                metricCell(label: i18n.t("hud.arrived"), value: String(format: "%.0f", stats.receivedFps), tint: .white)
                metricCell(label: i18n.t("hud.decoded"), value: String(format: "%.0f", stats.decodedFps), tint: .white)
                metricCell(label: i18n.t("hud.shown"), value: stats.presentedFps.map { String(format: "%.0f", $0) } ?? "—", tint: .green)
                metricCell(label: "P95", value: stats.p95Ms.map { String(format: "%.1f ms", $0) } ?? "—", tint: .white)
                metricCell(label: ">100 ms", value: String(stats.stalls), tint: .white)
            }
            HStack(spacing: 14) {
                metricCell(label: i18n.t("hud.target"), value: "\(stats.selectedFps) fps", tint: .white)
                let applied = stats.videoStatus?.effectiveFps
                metricCell(label: i18n.t("hud.applied"),
                           value: applied.map { "\($0) fps" } ?? i18n.t("hud.unknown"), tint: .white)
                if stats.videoStatus?.lastAccepted == false {
                    Text(i18n.t("hud.rejected")).foregroundStyle(.orange)
                } else if let applied, applied < stats.selectedFps {
                    Text(i18n.t("hud.limited")).foregroundStyle(.orange)
                }
            }
            .font(.system(size: 10, weight: .medium))
            if stats.playback != .playing {
                Text(playbackLabel).font(.system(size: 11, weight: .medium)).foregroundStyle(.secondary)
            }

            HStack(alignment: .bottom, spacing: 10) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(stats.width > 0 ? "\(stats.codecName) · \(stats.width)×\(stats.height)" : stats.codecName)
                        .font(.system(size: 10.5, weight: .medium, design: .monospaced))
                        .foregroundStyle(.white.opacity(0.85))
                    if let bw = stats.bbrBandwidthBps, bw > 0 {
                        Text("\(i18n.t("hud.est_bw")): \(formatBitrateBps(bw))")
                            .font(.system(size: 10, design: .monospaced))
                            .foregroundStyle(.white.opacity(0.58))
                    }
                }
                Spacer()
                // 16 槽实时下行码率迷你柱状波形
                HStack(alignment: .bottom, spacing: 2) {
                    let peak = max(1.0, stats.throughputHistory.max() ?? 1.0)
                    ForEach(Array(stats.throughputHistory.enumerated()), id: \.offset) { _, v in
                        RoundedRectangle(cornerRadius: 1.5, style: .continuous)
                            .fill(Color(red: 0.35, green: 0.78, blue: 1.0).opacity(0.85))
                            .frame(width: 4, height: max(2, CGFloat(v / peak) * 20))
                    }
                }
                .frame(height: 20)
            }
        }
        .foregroundStyle(.white)
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
        .frame(minWidth: 340, maxWidth: 420)
        .background(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .fill(Color.black.opacity(stats.opacity))
                .overlay(
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .strokeBorder(Color.white.opacity(0.16), lineWidth: 0.75)
                )
        )
        .shadow(color: .black.opacity(0.38), radius: 12, y: 3)
    }

    private func metricCell(label: String, value: String, tint: Color) -> some View {
        VStack(alignment: .leading, spacing: 1.5) {
            Text(label)
                .font(.system(size: 9.5, weight: .medium))
                .foregroundStyle(.white.opacity(0.56))
            Text(value)
                .font(.system(size: 11.5, weight: .semibold, design: .monospaced))
                .foregroundStyle(tint)
        }
    }

    private var pillSep: some View {
        Rectangle()
            .fill(Color.white.opacity(0.22))
            .frame(width: 1, height: 11)
    }
}
