import AppKit
import Foundation

/// macOS 双向剪贴板防泄露与防回环监视器：
/// - 检测到密码管理器隐私类型（`org.nspasteboard.ConcealedType` / `TransientType`）时静默跳过；
/// - 记录远端写入的 `changeCount` 与文本内容，彻底阻止 A→B→A 回环风暴；
/// - 文本内联上限 64 KiB。
public final class MacClipboardSync {
    private static let concealedType = NSPasteboard.PasteboardType("org.nspasteboard.ConcealedType")
    private static let transientType = NSPasteboard.PasteboardType("org.nspasteboard.TransientType")
    private static let inlineLimitBytes = 64 * 1024

    private var timer: Timer?
    private var lastChangeCount: Int = NSPasteboard.general.changeCount
    private var lastRemoteText: String?
    private var onLocalTextChange: ((String) -> Void)?

    public init() {}

    public func start(onLocalTextChange: @escaping (String) -> Void) {
        stop()
        self.onLocalTextChange = onLocalTextChange
        self.lastChangeCount = NSPasteboard.general.changeCount
        let t = Timer.scheduledTimer(withTimeInterval: 0.25, repeats: true) { [weak self] _ in
            self?.pollPasteboard()
        }
        RunLoop.main.add(t, forMode: .common)
        self.timer = t
    }

    public func stop() {
        timer?.invalidate()
        timer = nil
        onLocalTextChange = nil
    }

    /// 写入来自远端的剪贴板文本，并同步推进 `lastChangeCount` 防止触发回送。
    public func applyRemoteText(_ text: String) {
        guard !text.isEmpty else { return }
        let pb = NSPasteboard.general
        pb.clearContents()
        pb.setString(text, forType: .string)
        lastChangeCount = pb.changeCount
        lastRemoteText = text
    }

    private func pollPasteboard() {
        let pb = NSPasteboard.general
        let current = pb.changeCount
        guard current != lastChangeCount else { return }
        lastChangeCount = current

        let types = pb.types ?? []
        if types.contains(Self.concealedType) || types.contains(Self.transientType) {
            return
        }
        guard let text = pb.string(forType: .string), !text.isEmpty else { return }
        if text.utf8.count > Self.inlineLimitBytes { return }
        if text == lastRemoteText {
            lastRemoteText = nil
            return
        }
        onLocalTextChange?(text)
    }

    deinit {
        stop()
    }
}
