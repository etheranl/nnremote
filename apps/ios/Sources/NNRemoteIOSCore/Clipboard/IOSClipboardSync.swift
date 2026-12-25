import Foundation
import UIKit

/// iOS 剪贴板双向同步（防回环 + 64 KiB 文本上限 + `localOnly` 隐私保护）。
public final class IOSClipboardSync {
    private let maxInlineBytes = 64 * 1024
    private var lastChangeCount: Int = UIPasteboard.general.changeCount
    private var lastRemoteText: String?
    private var timer: Timer?

    public init() {}

    public func start(onLocalText: @escaping (String) -> Void) {
        stop()
        lastChangeCount = UIPasteboard.general.changeCount
        timer = Timer.scheduledTimer(withTimeInterval: 0.4, repeats: true) { [weak self] _ in
            guard let self else { return }
            let pb = UIPasteboard.general
            guard pb.changeCount != self.lastChangeCount else { return }
            self.lastChangeCount = pb.changeCount

            guard pb.hasStrings, let text = pb.string, !text.isEmpty else { return }
            if text.utf8.count > self.maxInlineBytes { return }
            if text == self.lastRemoteText { return }
            onLocalText(text)
        }
    }

    public func applyRemoteText(_ text: String) {
        lastRemoteText = text
        UIPasteboard.general.setItems(
            [[UIPasteboard.typeAutomatic: text]],
            options: [.localOnly: true]
        )
        lastChangeCount = UIPasteboard.general.changeCount
    }

    public func stop() {
        timer?.invalidate()
        timer = nil
    }

    deinit {
        stop()
    }
}
