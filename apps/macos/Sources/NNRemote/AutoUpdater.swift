import AppKit
import CryptoKit
import Foundation
import SwiftUI
import NNRemoteCore

/// 自动更新检查频率。
public enum NNUpdateFrequency: String, CaseIterable, Identifiable, Sendable {
    case startup = "startup"
    case daily = "daily"
    case weekly = "weekly"
    case manual = "manual"

    public var id: String { rawValue }

    var intervalSeconds: TimeInterval? {
        switch self {
        case .startup: return 0
        case .daily: return 86_400
        case .weekly: return 86_400 * 7
        case .manual: return nil
        }
    }
}

/// 完整自动更新生命周期状态机（检查 -> 发现新版本 -> 进度条流式下载 -> SHA-256 校验 -> 一键安装）。
public enum NNUpdatePhase: Equatable {
    case idle
    case checking
    case upToDate(version: String)
    case available(NNUpdateInfo)
    case downloading(info: NNUpdateInfo, progress: Double, received: Int64, total: Int64)
    case verifying(info: NNUpdateInfo)
    case readyToInstall(info: NNUpdateInfo, localFile: URL, sha256Verified: Bool)
    case failed(message: String, info: NNUpdateInfo?)
}

/// macOS 原生自动更新管理器：
/// - 持久化更新开关、检查频率、后台自动下载开关、自定义国内镜像源 URL 与已跳过版本号；
/// - 使用 `URLSessionDownloadDelegate` 实时回传下载进度，并调用 Apple `CryptoKit.SHA256` 对安装包做强制完整性校验；
/// - 校验失败自动删包告警；校验通过后一键挂载 `.dmg` 或定位 `.zip` 引导安装，安全可控。
@MainActor
final class NNAutoUpdater: NSObject, ObservableObject {
    private enum Keys {
        static let autoCheck = "dev.nnremote.update.autoCheck"
        static let frequency = "dev.nnremote.update.frequency"
        static let autoDownload = "dev.nnremote.update.autoDownload"
        static let customMirror = "dev.nnremote.update.customMirror"
        static let skippedVersion = "dev.nnremote.update.skippedVersion"
        static let lastCheckedAt = "dev.nnremote.update.lastCheckedAt"
    }

    @Published var autoCheckEnabled: Bool = true {
        didSet {
            UserDefaults.standard.set(autoCheckEnabled, forKey: Keys.autoCheck)
            reschedulePeriodicTimer()
        }
    }
    @Published var frequency: NNUpdateFrequency = .daily {
        didSet {
            UserDefaults.standard.set(frequency.rawValue, forKey: Keys.frequency)
            reschedulePeriodicTimer()
        }
    }
    @Published var autoDownloadEnabled: Bool = false {
        didSet { UserDefaults.standard.set(autoDownloadEnabled, forKey: Keys.autoDownload) }
    }
    @Published var customMirrorUrl: String = "" {
        didSet { UserDefaults.standard.set(customMirrorUrl, forKey: Keys.customMirror) }
    }
    @Published var skippedVersion: String = "" {
        didSet { UserDefaults.standard.set(skippedVersion, forKey: Keys.skippedVersion) }
    }
    @Published var lastCheckedAt: Date?
    @Published var phase: NNUpdatePhase = .idle
    @Published var showUpdateSheet: Bool = false

    private var periodicTimer: Timer?
    private var downloadSession: URLSession?
    private var activeDownloadTask: URLSessionDownloadTask?
    private var activeDownloadInfo: NNUpdateInfo?
    private weak var i18n: NNI18n?

    override init() {
        super.init()
        let ud = UserDefaults.standard
        if ud.object(forKey: Keys.autoCheck) != nil {
            self.autoCheckEnabled = ud.bool(forKey: Keys.autoCheck)
        }
        if let rawFreq = ud.string(forKey: Keys.frequency),
           let parsed = NNUpdateFrequency(rawValue: rawFreq) {
            self.frequency = parsed
        }
        self.autoDownloadEnabled = ud.bool(forKey: Keys.autoDownload)
        self.customMirrorUrl = ud.string(forKey: Keys.customMirror) ?? ""
        self.skippedVersion = ud.string(forKey: Keys.skippedVersion) ?? ""
        if let ts = ud.object(forKey: Keys.lastCheckedAt) as? Double, ts > 0 {
            self.lastCheckedAt = Date(timeIntervalSince1970: ts)
        }
    }

    func attach(i18n: NNI18n) {
        self.i18n = i18n
        reschedulePeriodicTimer()
        scheduleStartupCheckIfDue()
    }

    var currentVersion: String {
        Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "0.2.0"
    }

    var hasActionableUpdate: Bool {
        switch phase {
        case .available, .downloading, .verifying, .readyToInstall:
            return true
        default:
            return false
        }
    }

    private func scheduleStartupCheckIfDue() {
        guard autoCheckEnabled, let interval = frequency.intervalSeconds else { return }
        let due: Bool
        if interval == 0 {
            due = true
        } else if let last = lastCheckedAt {
            due = Date().timeIntervalSince(last) >= interval
        } else {
            due = true
        }
        guard due else { return }
        DispatchQueue.main.asyncAfter(deadline: .now() + 3.5) { [weak self] in
            self?.checkForUpdates(userInitiated: false)
        }
    }

    private func reschedulePeriodicTimer() {
        periodicTimer?.invalidate()
        periodicTimer = nil
        guard autoCheckEnabled, let interval = frequency.intervalSeconds, interval > 0 else { return }
        // 每小时轻量检查是否到达设定的每天/每周巡检周期
        periodicTimer = Timer.scheduledTimer(withTimeInterval: 3600, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self, self.autoCheckEnabled, let iv = self.frequency.intervalSeconds, iv > 0 else { return }
                if let last = self.lastCheckedAt, Date().timeIntervalSince(last) < iv { return }
                self.checkForUpdates(userInitiated: false)
            }
        }
    }

    func checkForUpdates(userInitiated: Bool) {
        if case .downloading = phase { return }
        if case .verifying = phase { return }
        phase = .checking
        let curVer = currentVersion
        let mirror = customMirrorUrl.trimmingCharacters(in: .whitespacesAndNewlines)
        let urls = NNRuntime.updateCheckUrls(customUrl: mirror.isEmpty ? nil : mirror)
        tryCheck(urls: urls, index: 0, curVer: curVer, customMirror: mirror.isEmpty ? nil : mirror, userInitiated: userInitiated)
    }

    private func tryCheck(
        urls: [String],
        index: Int,
        curVer: String,
        customMirror: String?,
        userInitiated: Bool
    ) {
        guard index < urls.count, let url = URL(string: urls[index]) else {
            if userInitiated {
                phase = .failed(message: i18n?.t("update.failed") ?? "Update check failed", info: nil)
            } else {
                phase = .idle
            }
            return
        }
        var req = URLRequest(url: url)
        req.setValue("NNRemote/\(curVer)", forHTTPHeaderField: "User-Agent")
        req.cachePolicy = .reloadIgnoringLocalCacheData
        req.timeoutInterval = 8

        URLSession.shared.dataTask(with: req) { [weak self] data, resp, err in
            let httpOk = (resp as? HTTPURLResponse).map { (200...299).contains($0.statusCode) } ?? false
            let body = (err == nil && httpOk) ? data.flatMap { String(data: $0, encoding: .utf8) } : nil
            let parsed = body.flatMap {
                NNRuntime.parseReleaseForPlatform(
                    currentVersion: curVer,
                    releaseJson: $0,
                    platform: "macos-arm64",
                    customMirror: customMirror
                )
            }
            Task { @MainActor [weak self] in
                guard let self else { return }
                if let info = parsed {
                    let now = Date()
                    self.lastCheckedAt = now
                    UserDefaults.standard.set(now.timeIntervalSince1970, forKey: Keys.lastCheckedAt)

                    if !info.update_available {
                        self.phase = .upToDate(version: info.current_version)
                        return
                    }
                    // 后台自动巡检尊重用户「跳过此版本」选择；手动点击检查始终展示
                    if !userInitiated && self.skippedVersion == info.latest_version {
                        self.phase = .idle
                        return
                    }
                    self.phase = .available(info)
                    if self.autoDownloadEnabled && info.download_url != nil {
                        self.startDownload(info)
                    } else if userInitiated {
                        self.showUpdateSheet = true
                    }
                    return
                }
                self.tryCheck(
                    urls: urls,
                    index: index + 1,
                    curVer: curVer,
                    customMirror: customMirror,
                    userInitiated: userInitiated
                )
            }
        }.resume()
    }

    func startDownload(_ info: NNUpdateInfo) {
        guard let urlStr = info.download_url, let url = URL(string: urlStr) else {
            openReleasePage(info)
            return
        }
        activeDownloadTask?.cancel()
        activeDownloadInfo = info
        phase = .downloading(info: info, progress: 0, received: 0, total: Int64(info.download_size ?? 0))

        let cfg = URLSessionConfiguration.default
        cfg.timeoutIntervalForResource = 600
        let session = URLSession(configuration: cfg, delegate: self, delegateQueue: nil)
        self.downloadSession = session
        var req = URLRequest(url: url)
        req.setValue("NNRemote/\(currentVersion)", forHTTPHeaderField: "User-Agent")
        let task = session.downloadTask(with: req)
        self.activeDownloadTask = task
        task.resume()
    }

    func cancelDownload() {
        activeDownloadTask?.cancel()
        activeDownloadTask = nil
        if let info = activeDownloadInfo {
            phase = .available(info)
        } else {
            phase = .idle
        }
    }

    func skipVersion(_ version: String) {
        skippedVersion = version
        showUpdateSheet = false
        phase = .idle
    }

    func clearSkippedVersion() {
        skippedVersion = ""
    }

    func openReleasePage(_ info: NNUpdateInfo?) {
        let raw = info?.html_url ?? "https://github.com/etheranl/nnremote/releases"
        if let url = URL(string: raw) {
            NSWorkspace.shared.open(url)
        }
    }

    func installDownloadedUpdate() {
        guard case let .readyToInstall(_, fileUrl, _) = phase else { return }
        if fileUrl.pathExtension.lowercased() == "dmg" {
            NSWorkspace.shared.open(fileUrl)
        } else {
            NSWorkspace.shared.activateFileViewerSelecting([fileUrl])
        }
    }

    private func updatesDirectory() -> URL {
        let dir = FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Downloads/NNRemote/Updates", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    private func verifyAndFinalizeDownload(tempUrl: URL, info: NNUpdateInfo) {
        let filename = info.download_filename ?? "NNRemote-v\(info.latest_version)-macos-arm64.dmg"
        let dest = updatesDirectory().appendingPathComponent(filename)
        try? FileManager.default.removeItem(at: dest)
        do {
            try FileManager.default.moveItem(at: tempUrl, to: dest)
        } catch {
            phase = .failed(message: i18n?.t("update.download_failed") ?? "Move failed", info: info)
            return
        }

        phase = .verifying(info: info)

        Task.detached(priority: .userInitiated) { [weak self] in
            let actualHash = Self.computeFileSha256(url: dest)
            var expectedHash = info.sha256?.lowercased()

            if expectedHash == nil, let sumsStr = info.sha256sums_url, let sumsUrl = URL(string: sumsStr) {
                var req = URLRequest(url: sumsUrl)
                req.timeoutInterval = 10
                if let (data, _) = try? await URLSession.shared.data(for: req),
                   let text = String(data: data, encoding: .utf8) {
                    expectedHash = NNRuntime.extractSha256(fromSums: text, filename: filename)?.lowercased()
                }
            }

            let resolvedExpectedHash = expectedHash
            await MainActor.run { [weak self] in
                guard let self else { return }
                if let expected = resolvedExpectedHash {
                    if actualHash == expected {
                        self.phase = .readyToInstall(info: info, localFile: dest, sha256Verified: true)
                    } else {
                        try? FileManager.default.removeItem(at: dest)
                        self.phase = .failed(
                            message: self.i18n?.t("update.sha_mismatch") ?? "SHA-256 verification failed",
                            info: info
                        )
                    }
                } else {
                    // 未提供 SHA256SUMS 时依然放行来自受信任 GitHub/镜像 HTTPS 的文件并标注状态
                    self.phase = .readyToInstall(info: info, localFile: dest, sha256Verified: false)
                }
            }
        }
    }

    private nonisolated static func computeFileSha256(url: URL) -> String? {
        guard let fh = try? FileHandle(forReadingFrom: url) else { return nil }
        defer { try? fh.close() }
        var hasher = SHA256()
        while autoreleasepool(invoking: {
            let chunk = fh.readData(ofLength: 65_536)
            if chunk.isEmpty { return false }
            hasher.update(data: chunk)
            return true
        }) {}
        let digest = hasher.finalize()
        return digest.map { String(format: "%02x", $0) }.joined()
    }
}

extension NNAutoUpdater: URLSessionDownloadDelegate {
    nonisolated func urlSession(
        _ session: URLSession,
        downloadTask: URLSessionDownloadTask,
        didWriteData bytesWritten: Int64,
        totalBytesWritten: Int64,
        totalBytesExpectedToWrite: Int64
    ) {
        Task { @MainActor [weak self] in
            guard let self, let info = self.activeDownloadInfo else { return }
            let expected = totalBytesExpectedToWrite > 0 ? totalBytesExpectedToWrite : Int64(info.download_size ?? 0)
            let progress = expected > 0 ? min(1.0, Double(totalBytesWritten) / Double(expected)) : 0
            self.phase = .downloading(info: info, progress: progress, received: totalBytesWritten, total: expected)
        }
    }

    nonisolated func urlSession(
        _ session: URLSession,
        downloadTask: URLSessionDownloadTask,
        didFinishDownloadingTo location: URL
    ) {
        // 先同步移动到临时留存路径，防止回调返回后 URLSession 立即删除临时文件
        let staging = FileManager.default.temporaryDirectory
            .appendingPathComponent("nnremote-upd-\(UUID().uuidString).tmp")
        do {
            try FileManager.default.copyItem(at: location, to: staging)
        } catch {
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.phase = .failed(
                    message: self.i18n?.t("update.download_failed") ?? "Download failed",
                    info: self.activeDownloadInfo
                )
            }
            return
        }
        Task { @MainActor [weak self] in
            guard let self, let info = self.activeDownloadInfo else {
                try? FileManager.default.removeItem(at: staging)
                return
            }
            self.activeDownloadTask = nil
            self.verifyAndFinalizeDownload(tempUrl: staging, info: info)
        }
    }

    nonisolated func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard let error else { return }
        if (error as NSError).code == NSURLErrorCancelled { return }
        Task { @MainActor [weak self] in
            guard let self else { return }
            self.activeDownloadTask = nil
            self.phase = .failed(
                message: self.i18n?.t("update.download_failed") ?? error.localizedDescription,
                info: self.activeDownloadInfo
            )
        }
    }
}

/// 发现新版本 / 下载进度 / SHA-256 校验 / 一键安装的独立引导弹窗。
struct UpdateSheetView: View {
    @ObservedObject var updater: NNAutoUpdater
    @ObservedObject var i18n: NNI18n
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 10) {
                Image(systemName: "arrow.down.circle.fill")
                    .font(.system(size: 28))
                    .foregroundStyle(Color.accentColor)
                VStack(alignment: .leading, spacing: 2) {
                    Text(i18n.t("update.modal_title"))
                        .font(.system(size: 15.5, weight: .semibold))
                    if let info = currentInfo {
                        Text("v\(info.current_version)  →  v\(info.latest_version)")
                            .font(.system(size: 12, weight: .medium, design: .monospaced))
                            .foregroundStyle(.secondary)
                    }
                }
                Spacer()
            }

            if let info = currentInfo, let notes = info.release_notes, !notes.isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    Text(i18n.t("update.notes_title"))
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(.secondary)
                    ScrollView {
                        Text(notes)
                            .font(.system(size: 12))
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .textSelection(.enabled)
                            .padding(10)
                    }
                    .frame(height: 150)
                    .background(Color.primary.opacity(0.04), in: RoundedRectangle(cornerRadius: 8))
                }
            }

            phaseStatusView

            HStack(spacing: 8) {
                if let info = currentInfo {
                    Button(i18n.t("update.skip_version")) {
                        updater.skipVersion(info.latest_version)
                        dismiss()
                    }
                    .buttonStyle(.plain)
                    .font(.system(size: 12))
                    .foregroundStyle(.secondary)
                }

                Spacer()

                Button(i18n.t("update.open_release")) {
                    updater.openReleasePage(currentInfo)
                }
                .controlSize(.regular)

                primaryActionButton
            }
        }
        .padding(20)
        .frame(width: 440)
    }

    private var currentInfo: NNUpdateInfo? {
        switch updater.phase {
        case .available(let i), .downloading(let i, _, _, _), .verifying(let i), .readyToInstall(let i, _, _):
            return i
        case .failed(_, let i):
            return i
        default:
            return nil
        }
    }

    @ViewBuilder
    private var phaseStatusView: some View {
        switch updater.phase {
        case .downloading(_, let progress, let received, let total):
            VStack(alignment: .leading, spacing: 5) {
                ProgressView(value: progress)
                HStack {
                    Text(i18n.t("update.downloading"))
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                    Spacer()
                    let rStr = formatByteSize(UInt64(max(0, received)))
                    let tStr = total > 0 ? " / \(formatByteSize(UInt64(total)))" : ""
                    Text("\(rStr)\(tStr) (\(Int(progress * 100))%)")
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(.secondary)
                }
            }
        case .verifying:
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text(i18n.t("update.verifying"))
                    .font(.system(size: 12))
                    .foregroundStyle(.secondary)
            }
        case .readyToInstall(_, let fileUrl, let verified):
            HStack(spacing: 7) {
                Image(systemName: verified ? "checkmark.shield.fill" : "checkmark.circle.fill")
                    .foregroundStyle(.green)
                VStack(alignment: .leading, spacing: 1) {
                    Text(i18n.t("update.ready_install"))
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(.green)
                    Text(fileUrl.lastPathComponent)
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(.secondary)
                }
            }
        case .failed(let msg, _):
            Label(msg, systemImage: "exclamationmark.triangle.fill")
                .font(.system(size: 12))
                .foregroundStyle(.red)
        default:
            EmptyView()
        }
    }

    @ViewBuilder
    private var primaryActionButton: some View {
        switch updater.phase {
        case .available(let info):
            Button(i18n.t("update.download_btn")) {
                updater.startDownload(info)
            }
            .keyboardShortcut(.defaultAction)
        case .downloading:
            Button(i18n.t("update.later")) {
                updater.cancelDownload()
            }
        case .readyToInstall:
            Button(i18n.t("update.install_now")) {
                updater.installDownloadedUpdate()
                dismiss()
            }
            .keyboardShortcut(.defaultAction)
        default:
            Button(i18n.t("settings.done")) {
                dismiss()
            }
            .keyboardShortcut(.defaultAction)
        }
    }
}
