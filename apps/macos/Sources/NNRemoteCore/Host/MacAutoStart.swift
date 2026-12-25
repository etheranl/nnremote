import Foundation

/// macOS 用户态 LaunchAgent 开机自启管理器（`~/Library/LaunchAgents/dev.nnremote.app.plist`）：
/// 无需 Root 权限，自启时传入 `--minimized` 静默驻留顶部菜单栏并自动恢复被控端。
public enum MacAutoStart {
    public static let label = "dev.nnremote.app"

    private static var plistURL: URL {
        FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/LaunchAgents", isDirectory: true)
            .appendingPathComponent("\(label).plist")
    }

    public static func isEnabled() -> Bool {
        FileManager.default.fileExists(atPath: plistURL.path)
    }

    @discardableResult
    public static func setEnabled(_ enabled: Bool) -> Bool {
        let fm = FileManager.default
        if !enabled {
            if fm.fileExists(atPath: plistURL.path) {
                try? fm.removeItem(at: plistURL)
            }
            return true
        }
        let exePath = Bundle.main.executablePath ?? ProcessInfo.processInfo.arguments.first ?? "/Applications/NNRemote.app/Contents/MacOS/NNRemote"
        let dir = plistURL.deletingLastPathComponent()
        do {
            try fm.createDirectory(at: dir, withIntermediateDirectories: true)
            let plist: [String: Any] = [
                "Label": label,
                "ProgramArguments": [exePath, "--minimized"],
                "RunAtLoad": true,
                "KeepAlive": false,
                "ProcessType": "Interactive",
            ]
            let data = try PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0)
            try data.write(to: plistURL, options: .atomic)
            return true
        } catch {
            NSLog("[NNRemote] 写入 LaunchAgent 失败: \(error)")
            return false
        }
    }
}
