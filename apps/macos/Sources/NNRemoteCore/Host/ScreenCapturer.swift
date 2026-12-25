import AppKit
import CoreMedia
import CoreVideo
import Foundation
import ScreenCaptureKit

/// 本地物理显示器描述（供多显示器切换器使用）。
public struct NNDisplayInfo: Identifiable, Equatable {
    public let displayId: UInt32
    public let width: Int
    public let height: Int
    public let isPrimary: Bool
    public var id: UInt32 { displayId }

    public init(displayId: UInt32, width: Int, height: Int, isPrimary: Bool) {
        self.displayId = displayId
        self.width = width
        self.height = height
        self.isPrimary = isPrimary
    }
}

/// macOS 原生采集器（ScreenCaptureKit）：
/// - 支持单应用独立窗口（`SCContentFilter(desktopIndependentWindow:)`）与多显示器整屏采集；
/// - 可选同步采集系统音频（`capturesAudio = true` + `excludesCurrentProcessAudio = true`，零虚拟声卡驱动）；
/// - NV12 直出零拷贝进入 VideoToolbox，编码前单槽位最新帧合并。
public final class ScreenCapturer: NSObject, SCStreamOutput, SCStreamDelegate {
    private let sampleQueue = DispatchQueue(label: "dev.nnremote.sck.sample", qos: .userInteractive)
    private let audioQueue = DispatchQueue(label: "dev.nnremote.sck.audio", qos: .userInteractive)
    private let encodeQueue = DispatchQueue(label: "dev.nnremote.vt.encode", qos: .userInteractive)
    private let slotLock = NSLock()

    private var stream: SCStream?
    private var encoder: VideoToolboxEncoder?
    private var pendingFrame: (CVPixelBuffer, UInt64)?
    private var encoderBusy: Bool = false
    private var hasEncodedFirstFrame: Bool = false
    private var allowNextIdleForKeyFrame: Bool = true
    private var startMonotonicNs: UInt64 = DispatchTime.now().uptimeNanoseconds

    private var onPacket: ((EncodedFramePacket) -> Void)?
    private var onAudioPcm: ((UInt64, UInt32, UInt8, [Int16]) -> Void)?
    private var onStreamStopped: ((Error?) -> Void)?
    private var audioAccumulator: [Int16] = []

    public static func listDisplays() -> [NNDisplayInfo] {
        let mainId = CGMainDisplayID()
        return NSScreen.screens.compactMap { screen -> NNDisplayInfo? in
            guard let num = screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber else {
                return nil
            }
            let did = num.uint32Value
            return NNDisplayInfo(
                displayId: did,
                width: Int(screen.frame.width),
                height: Int(screen.frame.height),
                isPrimary: did == mainId
            )
        }
    }

    public func startWindowCapture(
        windowId: UInt64,
        codec: NNVideoCodec,
        fps: Int = 60,
        hideCursorInVideo: Bool = true,
        captureAudio: Bool = false,
        onPacket: @escaping (EncodedFramePacket) -> Void,
        onAudioPcm: ((UInt64, UInt32, UInt8, [Int16]) -> Void)? = nil,
        onStopped: @escaping (Error?) -> Void
    ) async throws {
        stop()
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false)
        guard let scWin = content.windows.first(where: { UInt64($0.windowID) == windowId }) else {
            throw NSError(domain: "NNRemote.ScreenCapturer", code: 404, userInfo: [
                NSLocalizedDescriptionKey: "未找到目标窗口 window_id=\(windowId)"
            ])
        }
        let filter = SCContentFilter(desktopIndependentWindow: scWin)
        let scale = max(1, Int(NSScreen.main?.backingScaleFactor ?? 2))
        let w = max(64, Int(scWin.frame.width) * scale)
        let h = max(64, Int(scWin.frame.height) * scale)
        try await startWithFilter(
            filter,
            width: w,
            height: h,
            codec: codec,
            fps: fps,
            hideCursorInVideo: hideCursorInVideo,
            captureAudio: captureAudio,
            onPacket: onPacket,
            onAudioPcm: onAudioPcm,
            onStopped: onStopped
        )
    }

    public func startDisplayCapture(
        displayId: UInt32,
        codec: NNVideoCodec,
        fps: Int = 60,
        hideCursorInVideo: Bool = true,
        captureAudio: Bool = false,
        onPacket: @escaping (EncodedFramePacket) -> Void,
        onAudioPcm: ((UInt64, UInt32, UInt8, [Int16]) -> Void)? = nil,
        onStopped: @escaping (Error?) -> Void
    ) async throws {
        stop()
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        let scDisplay = (displayId != 0 ? content.displays.first(where: { $0.displayID == displayId }) : nil)
            ?? content.displays.first(where: { $0.displayID == CGMainDisplayID() })
            ?? content.displays.first
        guard let targetDisplay = scDisplay else {
            throw NSError(domain: "NNRemote.ScreenCapturer", code: 404, userInfo: [
                NSLocalizedDescriptionKey: "未找到可用显示器"
            ])
        }
        let filter = SCContentFilter(display: targetDisplay, excludingWindows: [])
        let scale = max(1, Int(NSScreen.main?.backingScaleFactor ?? 2))
        let w = max(64, Int(targetDisplay.width) * scale)
        let h = max(64, Int(targetDisplay.height) * scale)
        try await startWithFilter(
            filter,
            width: w,
            height: h,
            codec: codec,
            fps: fps,
            hideCursorInVideo: hideCursorInVideo,
            captureAudio: captureAudio,
            onPacket: onPacket,
            onAudioPcm: onAudioPcm,
            onStopped: onStopped
        )
    }

    private func startWithFilter(
        _ filter: SCContentFilter,
        width: Int,
        height: Int,
        codec: NNVideoCodec,
        fps: Int,
        hideCursorInVideo: Bool,
        captureAudio: Bool,
        onPacket: @escaping (EncodedFramePacket) -> Void,
        onAudioPcm: ((UInt64, UInt32, UInt8, [Int16]) -> Void)?,
        onStopped: @escaping (Error?) -> Void
    ) async throws {
        let codedW = VideoToolboxEncoder.align16(width)
        let codedH = VideoToolboxEncoder.align16(height)
        self.onPacket = onPacket
        self.onAudioPcm = onAudioPcm
        self.onStreamStopped = onStopped
        self.audioAccumulator.removeAll(keepingCapacity: true)
        self.startMonotonicNs = DispatchTime.now().uptimeNanoseconds

        let enc = try VideoToolboxEncoder(
            codec: codec,
            visibleWidth: width,
            visibleHeight: height,
            bitrateBps: 10_000_000,
            fps: fps,
            onEncoded: onPacket
        )
        self.encoder = enc

        let cfg = SCStreamConfiguration()
        cfg.width = Int(codedW)
        cfg.height = Int(codedH)
        cfg.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(max(1, fps)))
        cfg.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        cfg.showsCursor = !hideCursorInVideo
        cfg.queueDepth = 3
        if captureAudio && onAudioPcm != nil {
            cfg.capturesAudio = true
            cfg.excludesCurrentProcessAudio = true
            cfg.sampleRate = 48_000
            cfg.channelCount = 2
        }

        let scStream = SCStream(filter: filter, configuration: cfg, delegate: self)
        try scStream.addStreamOutput(self, type: .screen, sampleHandlerQueue: sampleQueue)
        if captureAudio && onAudioPcm != nil {
            try scStream.addStreamOutput(self, type: .audio, sampleHandlerQueue: audioQueue)
        }
        try await scStream.startCapture()
        self.stream = scStream
    }

    public func requestKeyFrame() {
        slotLock.lock()
        allowNextIdleForKeyFrame = true
        slotLock.unlock()
        encoder?.requestKeyFrame()
    }

    public func updateBitrate(_ bitrateBps: Int) {
        encoder?.updateBitrate(bitrateBps)
    }

    public func stop() {
        let oldStream = stream
        stream = nil
        if let oldStream {
            Task { try? await oldStream.stopCapture() }
        }
        slotLock.lock()
        pendingFrame = nil
        encoderBusy = false
        hasEncodedFirstFrame = false
        allowNextIdleForKeyFrame = true
        slotLock.unlock()
        encoder?.invalidate()
        encoder = nil
        onAudioPcm = nil
    }

    // MARK: - SCStreamOutput

    public func stream(
        _ stream: SCStream,
        didOutputSampleBuffer sampleBuffer: CMSampleBuffer,
        of type: SCStreamOutputType
    ) {
        guard CMSampleBufferIsValid(sampleBuffer) else { return }

        if type == .audio {
            handleAudioSampleBuffer(sampleBuffer)
            return
        }
        guard type == .screen else { return }

        // 静止画面零编码跳帧：ScreenCaptureKit 标记 `.idle`/`.blank`/`.suspended` 时跳过重复编码，
        // 若收到新订阅者的关键帧请求或首帧尚未发出则放行一帧以实现 <1ms 瞬时出图。
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
           let statusRaw = attachments.first?[.status] as? Int,
           let status = SCFrameStatus(rawValue: statusRaw),
           status != .complete {
            slotLock.lock()
            let shouldPassIdle = (status == .idle) && (!hasEncodedFirstFrame || allowNextIdleForKeyFrame)
            slotLock.unlock()
            if !shouldPassIdle {
                return
            }
        }

        guard let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else {
            return
        }
        let nowNs = DispatchTime.now().uptimeNanoseconds
        let ptsUs = (nowNs &- startMonotonicNs) / 1_000

        slotLock.lock()
        hasEncodedFirstFrame = true
        allowNextIdleForKeyFrame = false
        pendingFrame = (pixelBuffer, ptsUs)
        if encoderBusy {
            slotLock.unlock()
            return
        }
        encoderBusy = true
        slotLock.unlock()

        encodeQueue.async { [weak self] in
            self?.drainPreEncodeSlot()
        }
    }

    private func handleAudioSampleBuffer(_ sampleBuffer: CMSampleBuffer) {
        guard let cb = onAudioPcm,
              let fmtDesc = CMSampleBufferGetFormatDescription(sampleBuffer),
              let asbdPtr = CMAudioFormatDescriptionGetStreamBasicDescription(fmtDesc) else {
            return
        }
        let asbd = asbdPtr.pointee
        let channels = max(1, min(2, Int(asbd.mChannelsPerFrame)))
        let sampleRate = UInt32(asbd.mSampleRate > 0 ? asbd.mSampleRate : 48_000)
        let isFloat = (asbd.mFormatFlags & kAudioFormatFlagIsFloat) != 0
        let isNonInterleaved = (asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved) != 0

        var blockBuffer: CMBlockBuffer?
        let bufListSize = MemoryLayout<AudioBufferList>.size + MemoryLayout<AudioBuffer>.size * max(0, channels - 1)
        let rawPtr = UnsafeMutableRawPointer.allocate(byteCount: bufListSize, alignment: MemoryLayout<AudioBufferList>.alignment)
        defer { rawPtr.deallocate() }
        let ablPtr = rawPtr.bindMemory(to: AudioBufferList.self, capacity: 1)

        let status = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sampleBuffer,
            bufferListSizeNeededOut: nil,
            bufferListOut: ablPtr,
            bufferListSize: bufListSize,
            blockBufferAllocator: nil,
            blockBufferMemoryAllocator: nil,
            flags: kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment,
            blockBufferOut: &blockBuffer
        )
        guard status == noErr else { return }

        let buffers = UnsafeMutableAudioBufferListPointer(ablPtr)
        guard !buffers.isEmpty else { return }

        if isFloat && isNonInterleaved {
            let leftBuf = buffers[0]
            guard let lData = leftBuf.mData?.assumingMemoryBound(to: Float.self) else { return }
            let frames = Int(leftBuf.mDataByteSize) / MemoryLayout<Float>.size
            let rData = (buffers.count > 1 ? buffers[1].mData?.assumingMemoryBound(to: Float.self) : nil) ?? lData
            for i in 0..<frames {
                let l = Int16(max(-1.0, min(1.0, lData[i])) * 32767.0)
                audioAccumulator.append(l)
                if channels == 2 {
                    let r = Int16(max(-1.0, min(1.0, rData[i])) * 32767.0)
                    audioAccumulator.append(r)
                }
            }
        } else if isFloat {
            let b0 = buffers[0]
            guard let fData = b0.mData?.assumingMemoryBound(to: Float.self) else { return }
            let count = Int(b0.mDataByteSize) / MemoryLayout<Float>.size
            for i in 0..<count {
                audioAccumulator.append(Int16(max(-1.0, min(1.0, fData[i])) * 32767.0))
            }
        } else {
            let b0 = buffers[0]
            guard let iData = b0.mData?.assumingMemoryBound(to: Int16.self) else { return }
            let count = Int(b0.mDataByteSize) / MemoryLayout<Int16>.size
            for i in 0..<count {
                audioAccumulator.append(iData[i])
            }
        }

        // 每 20ms（960 采样/声道 = 1920 Int16 交错样本）推送一帧
        let chunkSamples = 960 * channels
        while audioAccumulator.count >= chunkSamples {
            let slice = Array(audioAccumulator.prefix(chunkSamples))
            audioAccumulator.removeFirst(chunkSamples)
            let nowNs = DispatchTime.now().uptimeNanoseconds
            let ptsUs = (nowNs &- startMonotonicNs) / 1_000
            cb(ptsUs, sampleRate, UInt8(channels), slice)
        }
    }

    private func drainPreEncodeSlot() {
        while true {
            slotLock.lock()
            guard let (pb, ptsUs) = pendingFrame else {
                encoderBusy = false
                slotLock.unlock()
                return
            }
            pendingFrame = nil
            slotLock.unlock()
            encoder?.encode(pixelBuffer: pb, ptsUs: ptsUs)
        }
    }

    public func stream(_ stream: SCStream, didStopWithError error: Error) {
        onStreamStopped?(error)
    }
}
