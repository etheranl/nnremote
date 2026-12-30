import AppKit
import CoreMedia
import CoreVideo
import Foundation
import ScreenCaptureKit
import VideoToolbox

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
/// - 可选同步采集系统音频（`capturesAudio = true` + `excludesCurrentProcessAudio = true`，支持待命/原子发布切换）；
/// - 按协商档位选择 `420v` / `x420` / `444v` / `x444`，并在 HDR10 模式下按 `RD-020` 核验 `CVPixelBuffer` 色彩附件，
///   必要时经 `VTPixelTransferSession` 显式转为 BT.2020 ST.2084 PQ 视频范围后再送入 VideoToolbox 硬件编码。
public final class ScreenCapturer: NSObject, SCStreamOutput, SCStreamDelegate {
    private let sampleQueue = DispatchQueue(label: "dev.nnremote.sck.sample", qos: .userInteractive)
    private let audioQueue = DispatchQueue(label: "dev.nnremote.sck.audio", qos: .userInteractive)
    private let encodeQueue = DispatchQueue(label: "dev.nnremote.vt.encode", qos: .userInteractive)
    private let slotLock = NSLock()
    private let audioLock = NSLock()

    private var stream: SCStream?
    private var encoder: VideoToolboxEncoder?
    private var transferSession: VTPixelTransferSession?
    private var transferPool: CVPixelBufferPool?
    private var transferPoolWidth: Int = 0
    private var transferPoolHeight: Int = 0
    private var transferPoolFormat: OSType = 0
    private var configuredCodec: NNVideoCodec = .h264_8Bit
    private var configuredColorSpace: NNVideoColorSpace = .sdrBt709
    private var expectedPixelFormat: OSType = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange

    private var pendingFrame: (CVPixelBuffer, UInt64)?
    private var encoderBusy: Bool = false
    private var hasEncodedFirstFrame: Bool = false
    private var allowNextIdleForKeyFrame: Bool = true
    private var startMonotonicNs: UInt64 = DispatchTime.now().uptimeNanoseconds
    private var audioClockOriginNs: UInt64 = DispatchTime.now().uptimeNanoseconds
    private var audioPublishingEnabled: Bool = true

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

    /// 查询指定物理显示器（`displayId == 0` 为主屏）当前是否处于 EDR/HDR 能力状态与参考亮度。
    public static func queryDisplayHdrState(displayId: UInt32) -> NNTargetDisplayState {
        let query = { () -> NNTargetDisplayState in
            let target = displayId == 0 ? CGMainDisplayID() : displayId
            let key = NSDeviceDescriptionKey("NSScreenNumber")
            let screen = NSScreen.screens.first(where: {
                ($0.deviceDescription[key] as? NSNumber)?.uint32Value == target
            }) ?? NSScreen.main
            guard let screen else {
                return NNTargetDisplayState(hdrActive: false, sdrWhiteNits: 203, maxLuminanceNits: 0)
            }
            let potential = screen.maximumPotentialExtendedDynamicRangeColorComponentValue
            let current = screen.maximumExtendedDynamicRangeColorComponentValue
            let hdrActive = potential > 1.0 && current > 1.05
            guard hdrActive else {
                return NNTargetDisplayState(hdrActive: false, sdrWhiteNits: 203, maxLuminanceNits: 0)
            }
            let refNits: UInt16 = 203
            let maxNits = UInt16(max(250, min(10_000, Int(round(Double(potential) * 100.0)))))
            return NNTargetDisplayState(hdrActive: true, sdrWhiteNits: refNits, maxLuminanceNits: maxNits)
        }
        if Thread.isMainThread {
            return query()
        }
        return DispatchQueue.main.sync(execute: query)
    }

    public func setAudioPublishingEnabled(_ enabled: Bool) {
        audioLock.lock()
        audioPublishingEnabled = enabled
        if !enabled {
            audioAccumulator.removeAll(keepingCapacity: true)
        }
        audioLock.unlock()
    }

    public func startWindowCapture(
        windowId: UInt64,
        codec: NNVideoCodec,
        colorSpace: NNVideoColorSpace = .sdrBt709,
        fps: Int = 60,
        initialBitrateBps: Int = 10_000_000,
        hideCursorInVideo: Bool = true,
        captureAudio: Bool = false,
        audioInitiallyPublishing: Bool = true,
        audioClockOriginNs: UInt64? = nil,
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
            colorSpace: colorSpace,
            fps: fps,
            initialBitrateBps: initialBitrateBps,
            hideCursorInVideo: hideCursorInVideo,
            captureAudio: captureAudio,
            audioInitiallyPublishing: audioInitiallyPublishing,
            audioClockOriginNs: audioClockOriginNs,
            onPacket: onPacket,
            onAudioPcm: onAudioPcm,
            onStopped: onStopped
        )
    }

    public func startDisplayCapture(
        displayId: UInt32,
        codec: NNVideoCodec,
        colorSpace: NNVideoColorSpace = .sdrBt709,
        fps: Int = 60,
        initialBitrateBps: Int = 10_000_000,
        hideCursorInVideo: Bool = true,
        captureAudio: Bool = false,
        audioInitiallyPublishing: Bool = true,
        audioClockOriginNs: UInt64? = nil,
        onPacket: @escaping (EncodedFramePacket) -> Void,
        onAudioPcm: ((UInt64, UInt32, UInt8, [Int16]) -> Void)? = nil,
        onStopped: @escaping (Error?) -> Void
    ) async throws {
        stop()
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        let requested = displayId == 0 ? CGMainDisplayID() : displayId
        let scDisplay = content.displays.first(where: { $0.displayID == requested })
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
            colorSpace: colorSpace,
            fps: fps,
            initialBitrateBps: initialBitrateBps,
            hideCursorInVideo: hideCursorInVideo,
            captureAudio: captureAudio,
            audioInitiallyPublishing: audioInitiallyPublishing,
            audioClockOriginNs: audioClockOriginNs,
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
        colorSpace: NNVideoColorSpace,
        fps: Int,
        initialBitrateBps: Int,
        hideCursorInVideo: Bool,
        captureAudio: Bool,
        audioInitiallyPublishing: Bool,
        audioClockOriginNs: UInt64?,
        onPacket: @escaping (EncodedFramePacket) -> Void,
        onAudioPcm: ((UInt64, UInt32, UInt8, [Int16]) -> Void)?,
        onStopped: @escaping (Error?) -> Void
    ) async throws {
        let clampedFps = max(15, min(144, fps))
        let codedW = VideoToolboxEncoder.align16(width)
        let codedH = VideoToolboxEncoder.align16(height)
        let pixFmt = VideoToolboxDecoder.preferredOutputPixelFormat(for: codec)

        self.configuredCodec = codec
        self.configuredColorSpace = colorSpace
        self.expectedPixelFormat = pixFmt
        self.onPacket = onPacket
        self.onAudioPcm = onAudioPcm
        self.onStreamStopped = onStopped
        self.startMonotonicNs = DispatchTime.now().uptimeNanoseconds
        self.audioClockOriginNs = audioClockOriginNs ?? self.startMonotonicNs

        audioLock.withLock {
            self.audioPublishingEnabled = audioInitiallyPublishing
            self.audioAccumulator.removeAll(keepingCapacity: true)
        }

        let requireHw = codec.is10Bit || codec.is444 || colorSpace == .hdr10PqBt2020
        let enc = try VideoToolboxEncoder(
            codec: codec,
            visibleWidth: width,
            visibleHeight: height,
            bitrateBps: max(500_000, min(initialBitrateBps, 500_000_000)),
            fps: clampedFps,
            colorSpace: colorSpace,
            requireHardware: requireHw,
            onEncoded: onPacket
        )
        if requireHw && !enc.isUsingHardwareEncoder {
            enc.invalidate()
            throw NSError(domain: "NNRemote.ScreenCapturer", code: 501, userInfo: [
                NSLocalizedDescriptionKey: "高规格编码器 \(codec) 未进入 VideoToolbox 硬件加速路径"
            ])
        }
        self.encoder = enc

        let cfg = SCStreamConfiguration()
        cfg.width = Int(codedW)
        cfg.height = Int(codedH)
        cfg.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(clampedFps))
        cfg.pixelFormat = pixFmt
        cfg.showsCursor = !hideCursorInVideo
        cfg.queueDepth = 3
        if colorSpace == .hdr10PqBt2020 {
            if #available(macOS 15.0, *) {
                cfg.captureDynamicRange = .hdrCanonicalDisplay
            }
            cfg.colorSpaceName = CGColorSpace.itur_2100_PQ
            cfg.colorMatrix = kCVImageBufferYCbCrMatrix_ITU_R_2020
        }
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
        encodeQueue.sync {
            if let xfer = self.transferSession {
                VTPixelTransferSessionInvalidate(xfer)
                self.transferSession = nil
            }
            self.transferPool = nil
            self.transferPoolWidth = 0
            self.transferPoolHeight = 0
            self.transferPoolFormat = 0
        }
        audioLock.lock()
        audioPublishingEnabled = false
        audioAccumulator.removeAll(keepingCapacity: false)
        audioLock.unlock()
        onAudioPcm = nil
    }

    // MARK: - RD-020 CVPixelBuffer Color & Pixel Format Verification / Conversion

    private static func hasExpectedAttachments(
        _ pb: CVPixelBuffer,
        expectedPixelFormat: OSType,
        colorSpace: NNVideoColorSpace
    ) -> Bool {
        guard CVPixelBufferGetPixelFormatType(pb) == expectedPixelFormat else { return false }
        guard colorSpace == .hdr10PqBt2020 else { return true }
        let p = CVBufferCopyAttachment(pb, kCVImageBufferColorPrimariesKey, nil)
        let t = CVBufferCopyAttachment(pb, kCVImageBufferTransferFunctionKey, nil)
        let m = CVBufferCopyAttachment(pb, kCVImageBufferYCbCrMatrixKey, nil)
        guard let p, let t, let m else { return false }
        return CFEqual(p, kCVImageBufferColorPrimaries_ITU_R_2020)
            && CFEqual(t, kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ)
            && CFEqual(m, kCVImageBufferYCbCrMatrix_ITU_R_2020)
    }

    /// RD-020: 仅当实际 `CVPixelBuffer` 像素格式与 BT.2020 + ST.2084 PQ + BT.2020 NCL 视频范围附件全部吻合时直通；
    /// 若 ScreenCaptureKit 输出为 P3-PQ / Extended Linear / 其它像素格式，经 `VTPixelTransferSession` 显式色彩空间转换后送编码，
    /// 严禁仅改标未转换的像素。
    private func preparePixelBufferForEncode(_ src: CVPixelBuffer) -> CVPixelBuffer? {
        if Self.hasExpectedAttachments(src, expectedPixelFormat: expectedPixelFormat, colorSpace: configuredColorSpace) {
            return src
        }
        let w = CVPixelBufferGetWidth(src)
        let h = CVPixelBufferGetHeight(src)
        guard w > 0, h > 0 else { return nil }

        if transferSession == nil {
            var sess: VTPixelTransferSession?
            guard VTPixelTransferSessionCreate(allocator: kCFAllocatorDefault, pixelTransferSessionOut: &sess) == noErr,
                  let sess else { return nil }
            let prim: CFString = (configuredColorSpace == .hdr10PqBt2020)
                ? kCVImageBufferColorPrimaries_ITU_R_2020
                : kCVImageBufferColorPrimaries_ITU_R_709_2
            let xfer: CFString = (configuredColorSpace == .hdr10PqBt2020)
                ? kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ
                : kCVImageBufferTransferFunction_ITU_R_709_2
            let mat: CFString = (configuredColorSpace == .hdr10PqBt2020)
                ? kCVImageBufferYCbCrMatrix_ITU_R_2020
                : kCVImageBufferYCbCrMatrix_ITU_R_709_2
            let stP = VTSessionSetProperty(sess, key: kVTPixelTransferPropertyKey_DestinationColorPrimaries, value: prim)
            let stT = VTSessionSetProperty(sess, key: kVTPixelTransferPropertyKey_DestinationTransferFunction, value: xfer)
            let stM = VTSessionSetProperty(sess, key: kVTPixelTransferPropertyKey_DestinationYCbCrMatrix, value: mat)
            if configuredColorSpace == .hdr10PqBt2020 && (stP != noErr || stT != noErr || stM != noErr) {
                VTPixelTransferSessionInvalidate(sess)
                return nil
            }
            transferSession = sess
        }

        if transferPool == nil || transferPoolWidth != w || transferPoolHeight != h || transferPoolFormat != expectedPixelFormat {
            let pbAttrs: [CFString: Any] = [
                kCVPixelBufferPixelFormatTypeKey: expectedPixelFormat,
                kCVPixelBufferWidthKey: w,
                kCVPixelBufferHeightKey: h,
                kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
            ]
            var pool: CVPixelBufferPool?
            guard CVPixelBufferPoolCreate(kCFAllocatorDefault, nil, pbAttrs as CFDictionary, &pool) == kCVReturnSuccess,
                  let pool else { return nil }
            transferPool = pool
            transferPoolWidth = w
            transferPoolHeight = h
            transferPoolFormat = expectedPixelFormat
        }

        guard let xferSess = transferSession, let pool = transferPool else { return nil }
        var dstOpt: CVPixelBuffer?
        guard CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, pool, &dstOpt) == kCVReturnSuccess,
              let dst = dstOpt else { return nil }

        if configuredColorSpace == .hdr10PqBt2020 {
            CVBufferSetAttachment(dst, kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_2020, .shouldPropagate)
            CVBufferSetAttachment(dst, kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ, .shouldPropagate)
            CVBufferSetAttachment(dst, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_2020, .shouldPropagate)
        } else {
            CVBufferSetAttachment(dst, kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2, .shouldPropagate)
            CVBufferSetAttachment(dst, kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_709_2, .shouldPropagate)
            CVBufferSetAttachment(dst, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2, .shouldPropagate)
        }

        let st = VTPixelTransferSessionTransferImage(xferSess, from: src, to: dst)
        guard st == noErr,
              Self.hasExpectedAttachments(dst, expectedPixelFormat: expectedPixelFormat, colorSpace: configuredColorSpace) else {
            return nil
        }
        return dst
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
        audioLock.lock()
        let isPublishing = audioPublishingEnabled
        audioLock.unlock()
        guard isPublishing,
              let cb = onAudioPcm,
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

        audioLock.lock()
        defer { audioLock.unlock() }
        guard audioPublishingEnabled else {
            audioAccumulator.removeAll(keepingCapacity: true)
            return
        }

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
        var chunksToSend: [[Int16]] = []
        while audioAccumulator.count >= chunkSamples {
            let slice = Array(audioAccumulator.prefix(chunkSamples))
            audioAccumulator.removeFirst(chunkSamples)
            chunksToSend.append(slice)
        }
        for slice in chunksToSend {
            let nowNs = DispatchTime.now().uptimeNanoseconds
            let ptsUs = (nowNs &- audioClockOriginNs) / 1_000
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
            if let readyPb = preparePixelBufferForEncode(pb) {
                encoder?.encode(pixelBuffer: readyPb, ptsUs: ptsUs)
            }
        }
    }

    public func stream(_ stream: SCStream, didStopWithError error: Error) {
        onStreamStopped?(error)
    }
}
