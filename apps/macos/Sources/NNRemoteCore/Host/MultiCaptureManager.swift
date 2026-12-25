import AppKit
import Foundation

/// 多窗口并发采集池（支持同时打开多个远端单应用窗口或整屏，上限 4 路硬编并发防耗尽硬件槽位）。
public final class MultiCaptureManager {
    private let maxConcurrentCaptures = 4
    private let lock = NSLock()
    private var activeCapturers: [UInt64: ScreenCapturer] = [:]

    public init() {}

    private func registerCapturer(windowEpoch: UInt64) -> ScreenCapturer {
        var evicted: [ScreenCapturer] = []
        let capturer = ScreenCapturer()
        lock.withLock {
            if let old = activeCapturers.removeValue(forKey: windowEpoch) {
                evicted.append(old)
            }
            if activeCapturers.count >= maxConcurrentCaptures, let oldestKey = activeCapturers.keys.first {
                if let old = activeCapturers.removeValue(forKey: oldestKey) {
                    evicted.append(old)
                }
            }
            activeCapturers[windowEpoch] = capturer
        }
        for old in evicted {
            old.stop()
        }
        return capturer
    }

    public func startCapture(
        windowEpoch: UInt64,
        scopeKind: NNShareScopeKind,
        targetId: UInt64,
        codec: NNVideoCodec,
        fps: Int = 60,
        hideCursorInVideo: Bool = true,
        captureAudio: Bool = false,
        onPacket: @escaping (EncodedFramePacket) -> Void,
        onAudioPcm: ((UInt64, UInt32, UInt8, [Int16]) -> Void)? = nil,
        onStopped: @escaping (Error?) -> Void
    ) async throws {
        // 先回收旧的同 windowEpoch 采集器，若达到上限则淘汰最早的一路
        let isFirstStream = lock.withLock { activeCapturers.isEmpty || (activeCapturers.count == 1 && activeCapturers[windowEpoch] != nil) }
        let capturer = registerCapturer(windowEpoch: windowEpoch)
        let enableAudio = captureAudio && isFirstStream

        switch scopeKind {
        case .singleWindow:
            try await capturer.startWindowCapture(
                windowId: targetId,
                codec: codec,
                fps: fps,
                hideCursorInVideo: hideCursorInVideo,
                captureAudio: enableAudio,
                onPacket: onPacket,
                onAudioPcm: enableAudio ? onAudioPcm : nil,
                onStopped: onStopped
            )
        case .display, .authorizedApp:
            try await capturer.startDisplayCapture(
                displayId: UInt32(targetId),
                codec: codec,
                fps: fps,
                hideCursorInVideo: hideCursorInVideo,
                captureAudio: enableAudio,
                onPacket: onPacket,
                onAudioPcm: enableAudio ? onAudioPcm : nil,
                onStopped: onStopped
            )
        }
    }

    public func stopCapture(windowEpoch: UInt64) {
        lock.lock()
        let old = activeCapturers.removeValue(forKey: windowEpoch)
        lock.unlock()
        old?.stop()
    }

    public func requestKeyFrame(windowEpoch: UInt64) {
        lock.lock()
        let cap = activeCapturers[windowEpoch]
        lock.unlock()
        cap?.requestKeyFrame()
    }

    /// 实时热更新全部活动编码器的目标码率（由 Trendline ABR + BBR3 闭环驱动，零采集重建）。
    public func updateBitrateAll(_ bitrateBps: Int) {
        lock.lock()
        let all = Array(activeCapturers.values)
        lock.unlock()
        let perStream = max(800_000, bitrateBps / max(1, all.count))
        for c in all {
            c.updateBitrate(perStream)
        }
    }

    public func stopAll() {
        lock.lock()
        let all = Array(activeCapturers.values)
        activeCapturers.removeAll()
        lock.unlock()
        for c in all {
            c.stop()
        }
    }

    deinit {
        stopAll()
    }
}
