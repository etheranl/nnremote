import AppKit
import Foundation

/// 多窗口并发采集池（支持同时打开多个远端单应用窗口或整屏，上限 4 路活跃硬编并发防耗尽硬件槽位）：
/// - 支持 `v2` 确认式热切换（`prepareCapture` 预建影子采集与编码并等待首张合规 IDR 就绪 -> `activateCapture` 原子切换 / `cancelPreparedCapture` 回滚）；
/// - 音频单发布者原子交接：影子采集以待命状态（`audioInitiallyPublishing = false`）预热，旧采集器退订时在单把锁内把发布权交接给新采集器，确保零断音、零双份叠音且 PTS 单调连续；
/// - 按 `captureId` 定向更新码率（`updateBitrate(windowEpoch:bitrateBps:)`），避免多路并发下的全局均分串扰。
public final class MultiCaptureManager: @unchecked Sendable {
    private final class PacketGate: @unchecked Sendable {
        private let lock = NSLock()
        private let codec: NNVideoCodec
        private let colorSpace: NNVideoColorSpace
        private let onPacket: (EncodedFramePacket) -> Void
        private var activated: Bool
        private var stagedIdr: EncodedFramePacket?
        private var readySignaled: Bool = false
        private let firstIdrSem = DispatchSemaphore(value: 0)
        private var firstIdrError: String?

        init(
            codec: NNVideoCodec,
            colorSpace: NNVideoColorSpace,
            initiallyActive: Bool,
            onPacket: @escaping (EncodedFramePacket) -> Void
        ) {
            self.codec = codec
            self.colorSpace = colorSpace
            self.activated = initiallyActive
            self.onPacket = onPacket
        }

        func ingest(_ pkt: EncodedFramePacket) {
            var forward: EncodedFramePacket?
            lock.lock()
            if !readySignaled && pkt.kind == .idrWithConfig {
                if codec.isHevc && (codec.is10Bit || codec.is444 || colorSpace == .hdr10PqBt2020) {
                    if let sps = VideoToolboxEncoder.parseHevcSps(annexB: pkt.annexBData),
                       sps.matches(codec: codec, colorSpace: colorSpace) {
                        stagedIdr = pkt
                        readySignaled = true
                        firstIdrSem.signal()
                    } else {
                        firstIdrError = "HEVC SPS/VUI 与协商配置不符"
                        readySignaled = true
                        firstIdrSem.signal()
                        lock.unlock()
                        return
                    }
                } else {
                    stagedIdr = pkt
                    readySignaled = true
                    firstIdrSem.signal()
                }
            }
            if activated {
                forward = pkt
            } else if pkt.kind == .idrWithConfig && firstIdrError == nil {
                stagedIdr = pkt
            }
            lock.unlock()
            if let forward {
                onPacket(forward)
            }
        }

        func waitFirstVerifiedIdr(timeout: DispatchTimeInterval) -> Result<Void, Error> {
            let waitRes = firstIdrSem.wait(timeout: .now() + timeout)
            lock.lock()
            let err = firstIdrError
            let hasIdr = stagedIdr != nil
            lock.unlock()
            if waitRes == .timedOut {
                return .failure(NSError(domain: "NNRemote.MultiCapture", code: 504, userInfo: [
                    NSLocalizedDescriptionKey: "影子采集器未在超时内产出首帧 IDR"
                ]))
            }
            if let err {
                return .failure(NSError(domain: "NNRemote.MultiCapture", code: 422, userInfo: [
                    NSLocalizedDescriptionKey: err
                ]))
            }
            guard hasIdr else {
                return .failure(NSError(domain: "NNRemote.MultiCapture", code: 500, userInfo: [
                    NSLocalizedDescriptionKey: "影子采集器未就绪首帧 IDR"
                ]))
            }
            return .success(())
        }

        func activate() {
            var initial: EncodedFramePacket?
            lock.lock()
            if !activated {
                activated = true
                initial = stagedIdr
                stagedIdr = nil
            }
            lock.unlock()
            if let initial {
                onPacket(initial)
            }
        }
    }

    private struct Entry {
        let capturer: ScreenCapturer
        let gate: PacketGate
        let audioCapable: Bool
        let activatedSeq: UInt64
    }

    private let maxConcurrentCaptures = 4
    private let lock = NSLock()
    private var activeCapturers: [UInt64: Entry] = [:]
    private var preparedCapturers: [UInt64: Entry] = [:]
    private var audioOwnerId: UInt64?
    private var activationCounter: UInt64 = 0
    private let sharedAudioClockOriginNs: UInt64 = DispatchTime.now().uptimeNanoseconds

    public init() {}

    /// `v2` 确认式预建影子采集：同步启动 ScreenCapturer + VideoToolboxEncoder，等待首张经 SPS/VUI 核验的 IDR 就绪。
    /// 期间不向远端发视频帧，也不抢占音频发布权；失败自动清理，不影响现有活跃流。
    public func prepareCapture(
        captureId: UInt64,
        scopeKind: NNShareScopeKind,
        targetId: UInt64,
        codec: NNVideoCodec,
        colorSpace: NNVideoColorSpace,
        fps: Int,
        initialBitrateBps: Int,
        hideCursorInVideo: Bool,
        captureAudio: Bool,
        timeout: DispatchTimeInterval = .milliseconds(2500),
        onPacket: @escaping (EncodedFramePacket) -> Void,
        onAudioPcm: ((UInt64, UInt32, UInt8, [Int16]) -> Void)?,
        onStopped: @escaping (Error?) -> Void
    ) async throws {
        let capturer = ScreenCapturer()
        let gate = PacketGate(codec: codec, colorSpace: colorSpace, initiallyActive: false, onPacket: onPacket)
        let audioCapable = captureAudio && onAudioPcm != nil
        let entry = Entry(capturer: capturer, gate: gate, audioCapable: audioCapable, activatedSeq: 0)

        let replaced = try lock.withLock { () throws -> Entry? in
            if activeCapturers[captureId] == nil && preparedCapturers[captureId] == nil
                && (activeCapturers.count + preparedCapturers.count) >= maxConcurrentCaptures * 2 {
                throw NSError(domain: "NNRemote.ScreenCapturer", code: 429,
                              userInfo: [NSLocalizedDescriptionKey: "当前采集器数量已达上限"])
            }
            return preparedCapturers.updateValue(entry, forKey: captureId)
        }
        replaced?.capturer.stop()

        var ready = false
        defer {
            if !ready {
                let removed = lock.withLock { () -> Entry? in
                    guard preparedCapturers[captureId]?.capturer === capturer else { return nil }
                    return preparedCapturers.removeValue(forKey: captureId)
                }
                removed?.capturer.stop()
            }
        }

        switch scopeKind {
        case .singleWindow:
            try await capturer.startWindowCapture(
                windowId: targetId,
                codec: codec,
                colorSpace: colorSpace,
                fps: fps,
                initialBitrateBps: initialBitrateBps,
                hideCursorInVideo: hideCursorInVideo,
                captureAudio: audioCapable,
                audioInitiallyPublishing: false,
                audioClockOriginNs: sharedAudioClockOriginNs,
                onPacket: { pkt in gate.ingest(pkt) },
                onAudioPcm: audioCapable ? onAudioPcm : nil,
                onStopped: onStopped
            )
        case .authorizedApp:
            throw NSError(domain: "NNRemote.ScreenCapturer", code: 403)
        case .display:
            try await capturer.startDisplayCapture(
                displayId: UInt32(targetId),
                codec: codec,
                colorSpace: colorSpace,
                fps: fps,
                initialBitrateBps: initialBitrateBps,
                hideCursorInVideo: hideCursorInVideo,
                captureAudio: audioCapable,
                audioInitiallyPublishing: false,
                audioClockOriginNs: sharedAudioClockOriginNs,
                onPacket: { pkt in gate.ingest(pkt) },
                onAudioPcm: audioCapable ? onAudioPcm : nil,
                onStopped: onStopped
            )
        }

        // 在阻塞队列上等待首张校验通过的 IDR，避免阻塞 Swift Concurrency 协作线程池
        let idrResult: Result<Void, Error> = await withCheckedContinuation { cont in
            DispatchQueue.global(qos: .userInteractive).async {
                cont.resume(returning: gate.waitFirstVerifiedIdr(timeout: timeout))
            }
        }
        try idrResult.get()
        ready = true
    }

    public func cancelPreparedCapture(captureId: UInt64) {
        let removed = lock.withLock { preparedCapturers.removeValue(forKey: captureId) }
        removed?.capturer.stop()
    }

    /// 原子提交已预建的影子采集器进入活跃发布状态（若尚无音频发布者，则立即接管系统音频发布权）。
    @discardableResult
    public func activatePreparedCapture(captureId: UInt64) -> Bool {
        var promoted: Entry?
        var replacedActive: Entry?
        lock.withLock {
            guard let staged = preparedCapturers.removeValue(forKey: captureId) else { return }
            activationCounter += 1
            let activeEntry = Entry(
                capturer: staged.capturer,
                gate: staged.gate,
                audioCapable: staged.audioCapable,
                activatedSeq: activationCounter
            )
            replacedActive = activeCapturers.updateValue(activeEntry, forKey: captureId)
            if audioOwnerId == nil && activeEntry.audioCapable {
                audioOwnerId = captureId
                activeEntry.capturer.setAudioPublishingEnabled(true)
            }
            promoted = activeEntry
        }
        replacedActive?.capturer.stop()
        promoted?.gate.activate()
        return promoted != nil
    }

    public func startCapture(
        windowEpoch: UInt64,
        scopeKind: NNShareScopeKind,
        targetId: UInt64,
        codec: NNVideoCodec,
        colorSpace: NNVideoColorSpace = .sdrBt709,
        fps: Int = 60,
        initialBitrateBps: Int = 10_000_000,
        hideCursorInVideo: Bool = true,
        captureAudio: Bool = false,
        onPacket: @escaping (EncodedFramePacket) -> Void,
        onAudioPcm: ((UInt64, UInt32, UInt8, [Int16]) -> Void)? = nil,
        onStopped: @escaping (Error?) -> Void
    ) async throws {
        let capturer = ScreenCapturer()
        let gate = PacketGate(codec: codec, colorSpace: colorSpace, initiallyActive: true, onPacket: onPacket)
        let audioCapable = captureAudio && onAudioPcm != nil
        let (previous, becomeAudioOwner) = try lock.withLock { () throws -> (Entry?, Bool) in
            guard activeCapturers[windowEpoch] != nil || activeCapturers.count < maxConcurrentCaptures else {
                throw NSError(domain: "NNRemote.ScreenCapturer", code: 429,
                              userInfo: [NSLocalizedDescriptionKey: "当前采集器数量已达上限"])
            }
            activationCounter += 1
            let entry = Entry(capturer: capturer, gate: gate, audioCapable: audioCapable, activatedSeq: activationCounter)
            let prev = activeCapturers.updateValue(entry, forKey: windowEpoch)
            let ownAudio = audioCapable && (audioOwnerId == nil || audioOwnerId == windowEpoch)
            if ownAudio {
                audioOwnerId = windowEpoch
            }
            return (prev, ownAudio)
        }
        previous?.capturer.stop()

        var started = false
        defer {
            var toStop: ScreenCapturer?
            lock.withLock {
                guard activeCapturers[windowEpoch]?.capturer === capturer else {
                    toStop = capturer
                    return
                }
                if !started {
                    activeCapturers.removeValue(forKey: windowEpoch)
                    if audioOwnerId == windowEpoch {
                        audioOwnerId = nil
                        promoteNextAudioOwnerLocked()
                    }
                    toStop = capturer
                }
            }
            toStop?.stop()
        }

        switch scopeKind {
        case .singleWindow:
            try await capturer.startWindowCapture(
                windowId: targetId,
                codec: codec,
                colorSpace: colorSpace,
                fps: fps,
                initialBitrateBps: initialBitrateBps,
                hideCursorInVideo: hideCursorInVideo,
                captureAudio: audioCapable,
                audioInitiallyPublishing: becomeAudioOwner,
                audioClockOriginNs: sharedAudioClockOriginNs,
                onPacket: { pkt in gate.ingest(pkt) },
                onAudioPcm: audioCapable ? onAudioPcm : nil,
                onStopped: onStopped
            )
        case .authorizedApp:
            throw NSError(domain: "NNRemote.ScreenCapturer", code: 403)
        case .display:
            try await capturer.startDisplayCapture(
                displayId: UInt32(targetId),
                codec: codec,
                colorSpace: colorSpace,
                fps: fps,
                initialBitrateBps: initialBitrateBps,
                hideCursorInVideo: hideCursorInVideo,
                captureAudio: audioCapable,
                audioInitiallyPublishing: becomeAudioOwner,
                audioClockOriginNs: sharedAudioClockOriginNs,
                onPacket: { pkt in gate.ingest(pkt) },
                onAudioPcm: audioCapable ? onAudioPcm : nil,
                onStopped: onStopped
            )
        }
        started = true
    }

    public func stopCapture(windowEpoch: UInt64) {
        var oldActive: Entry?
        var oldPrepared: Entry?
        lock.withLock {
            oldActive = activeCapturers.removeValue(forKey: windowEpoch)
            oldPrepared = preparedCapturers.removeValue(forKey: windowEpoch)
            if audioOwnerId == windowEpoch {
                // 在单把锁内同步关闭旧发布者并提升新活跃音频采集者，确保零双份叠音与零断档
                oldActive?.capturer.setAudioPublishingEnabled(false)
                audioOwnerId = nil
                promoteNextAudioOwnerLocked()
            }
        }
        oldActive?.capturer.stop()
        oldPrepared?.capturer.stop()
    }

    private func promoteNextAudioOwnerLocked() {
        let candidate = activeCapturers
            .filter { $0.value.audioCapable }
            .max(by: { $0.value.activatedSeq < $1.value.activatedSeq })
        if let (nextId, nextEntry) = candidate {
            audioOwnerId = nextId
            nextEntry.capturer.setAudioPublishingEnabled(true)
        }
    }

    public func requestKeyFrame(windowEpoch: UInt64) {
        let cap = lock.withLock { activeCapturers[windowEpoch]?.capturer }
        cap?.requestKeyFrame()
    }

    /// 按 `captureId` 定向热更新单路编码器目标码率（C-ABI v2 每路预算模型，严禁全局均分）。
    public func updateBitrate(windowEpoch: UInt64, bitrateBps: Int) {
        let cap = lock.withLock {
            activeCapturers[windowEpoch]?.capturer ?? preparedCapturers[windowEpoch]?.capturer
        }
        cap?.updateBitrate(max(500_000, min(bitrateBps, 500_000_000)))
    }

    /// 兼容旧版 v1 全局码率回调：仅在未启用 v2 分路回调时均分到全部活跃流。
    public func updateBitrateAll(_ bitrateBps: Int) {
        let all = lock.withLock { Array(activeCapturers.values) }
        let perStream = max(800_000, bitrateBps / max(1, all.count))
        for entry in all {
            entry.capturer.updateBitrate(perStream)
        }
    }

    public func stopAll() {
        let (allActive, allPrepared) = lock.withLock { () -> ([Entry], [Entry]) in
            let a = Array(activeCapturers.values)
            let p = Array(preparedCapturers.values)
            activeCapturers.removeAll()
            preparedCapturers.removeAll()
            audioOwnerId = nil
            return (a, p)
        }
        for e in allActive { e.capturer.stop() }
        for e in allPrepared { e.capturer.stop() }
    }

    deinit {
        stopAll()
    }
}
