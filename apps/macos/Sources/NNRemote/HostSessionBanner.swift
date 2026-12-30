import AppKit
import Foundation
import SwiftUI
import NNRemoteCore

/// 被控端桌面顶部悬浮实时控制状态胶囊（类似 macOS 屏幕共享 / Parsec Host 指示条）：
/// - 当主窗口关闭退居菜单栏时，用户仍一眼看清是谁正在控制本机、网络路径/延迟/推流网速，并可一键断开；
/// - 使用 `.nonactivatingPanel` + `.floating` 级别，绝不抢占本机应用键盘焦点，支持自由拖动位置。
@MainActor
final class HostSessionBannerController {
    private var panel: NSPanel?
    private weak var appState: AppModel?

    func sync(with state: AppModel) {
        self.appState = state
        let shouldShow = state.hostRunning && !state.activeHostSessions.isEmpty && state.showHostControlBanner
        if !shouldShow {
            panel?.orderOut(nil)
            return
        }
        if panel == nil {
            createPanel(state: state)
        }
        panel?.orderFrontRegardless()
    }

    func hide() {
        panel?.orderOut(nil)
    }

    private func createPanel(state: AppModel) {
        let contentView = HostSessionBannerView(model: state)
        let hosting = NSHostingView(rootView: contentView)
        hosting.frame = NSRect(x: 0, y: 0, width: 460, height: 38)

        let p = NSPanel(
            contentRect: NSRect(x: 0, y: 0, width: 460, height: 38),
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        p.isFloatingPanel = true
        p.level = .statusBar
        p.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        p.backgroundColor = .clear
        p.isOpaque = false
        p.hasShadow = true
        p.isMovableByWindowBackground = true
        p.hidesOnDeactivate = false
        p.contentView = hosting

        if let screen = NSScreen.main {
            let vf = screen.visibleFrame
            let x = vf.midX - 230
            let y = vf.maxY - 46
            p.setFrameOrigin(NSPoint(x: x, y: y))
        }
        self.panel = p
    }
}

private struct HostSessionBannerView: View {
    @ObservedObject var model: AppModel
    @ObservedObject var i18n: NNI18n

    init(model: AppModel) {
        self.model = model
        self.i18n = model.i18n
    }

    var body: some View {
        if let first = model.activeHostSessions.first {
            let elapsed = max(0, Int(Date().timeIntervalSince1970) - Int(first.connected_at_unix_s))
            HStack(spacing: 8) {
                Circle()
                    .fill(first.read_only ? Color.blue : Color.green)
                    .frame(width: 8, height: 8)
                    .shadow(color: (first.read_only ? Color.blue : Color.green).opacity(0.7), radius: 4)

                Text(first.read_only ? i18n.t("host.active.view_title") : i18n.t("host.active.banner_title"))
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(.white.opacity(0.80))

                Text(first.client_label.isEmpty ? String(first.peer_id.prefix(8)) : first.client_label)
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(.white)
                    .lineLimit(1)

                if model.activeHostSessions.count > 1 {
                    Text("+\(model.activeHostSessions.count - 1)")
                        .font(.system(size: 10.5, weight: .bold, design: .monospaced))
                        .padding(.horizontal, 5)
                        .padding(.vertical, 1.5)
                        .background(Color.white.opacity(0.18), in: Capsule())
                }

                Rectangle()
                    .fill(Color.white.opacity(0.22))
                    .frame(width: 1, height: 12)

                Text("\(NNConnectionTransportKind.classify(isRelay: first.is_relay, remoteAddr: first.remote_addr).shortLabel) \(String(format: "%.1fms", first.rtt_ms))")
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(.white.opacity(0.88))

                Text("↑ \(formatBitrateBps(first.tx_bps))")
                    .font(.system(size: 11, weight: .medium, design: .monospaced))
                    .foregroundStyle(Color(red: 0.45, green: 0.86, blue: 1.0))

                Text(formatDurationSecs(elapsed))
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(.white.opacity(0.65))

                Button {
                    model.disconnectHostSession(first.session_id)
                } label: {
                    Text(i18n.t("host.active.disconnect"))
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 3.5)
                        .background(Color.red.opacity(0.85), in: Capsule())
                }
                .buttonStyle(.plain)
            }
            .padding(.horizontal, 13)
            .padding(.vertical, 7)
            .background(
                Capsule(style: .continuous)
                    .fill(Color(NSColor.windowBackgroundColor).opacity(0.05))
                    .background(Color.black.opacity(0.82), in: Capsule(style: .continuous))
                    .overlay(
                        Capsule(style: .continuous)
                            .strokeBorder(Color.white.opacity(0.18), lineWidth: 0.8)
                    )
            )
            .fixedSize()
        }
    }
}
