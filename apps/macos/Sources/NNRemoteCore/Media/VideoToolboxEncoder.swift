import Foundation
import CoreMedia
import CoreVideo
import VideoToolbox

public struct EncodedFramePacket {
    public let codec: NNVideoCodec
    public let kind: NNFrameKind
    public let segmentId: UInt64
    public let frameSeq: UInt64
    public let ptsUs: UInt64
    public let codedWidth: UInt16
    public let codedHeight: UInt16
    public let visibleWidth: UInt16
    public let visibleHeight: UInt16
    public let annexBData: Data
}

/// 硬件视频编码器（macOS VideoToolbox）：
/// - 必选支持 `H.264 8-bit`，按协商支持 `HEVC 8-bit Main`；
/// - 强制关闭 B 帧（`AllowFrameReordering = false`）并启用低延迟实时模式；
/// - IDR 帧自动前置 Annex-B 参数集（H.264 SPS/PPS 或 HEVC VPS/SPS/PPS）；
/// - 发生 `kVTInvalidSessionErr`（如睡眠唤醒）时自动重建会话并强制补发新 IDR。
public final class VideoToolboxEncoder {
    private var session: VTCompressionSession?
    private let codec: NNVideoCodec
    private let codedWidth: UInt16
    private let codedHeight: UInt16
    private let visibleWidth: UInt16
    private let visibleHeight: UInt16
    private var bitrateBps: Int
    private let fps: Int

    private let lock = NSLock()
    private var segmentId: UInt64 = 0
    private var frameSeq: UInt64 = 0
    private var forceNextKeyFrame: Bool = true
    private let onEncoded: (EncodedFramePacket) -> Void

    public static func align16(_ v: Int) -> UInt16 {
        let clamped = max(16, min(v, Int(UInt16.max) - 16))
        let rem = clamped % 16
        return UInt16(rem == 0 ? clamped : clamped + (16 - rem))
    }

    public init(
        codec: NNVideoCodec,
        visibleWidth: Int,
        visibleHeight: Int,
        bitrateBps: Int = 8_000_000,
        fps: Int = 60,
        onEncoded: @escaping (EncodedFramePacket) -> Void
    ) throws {
        self.codec = codec
        self.visibleWidth = UInt16(max(2, min(visibleWidth, Int(UInt16.max))))
        self.visibleHeight = UInt16(max(2, min(visibleHeight, Int(UInt16.max))))
        self.codedWidth = Self.align16(visibleWidth)
        self.codedHeight = Self.align16(visibleHeight)
        self.bitrateBps = bitrateBps
        self.fps = fps
        self.onEncoded = onEncoded
        try createSession()
    }

    deinit {
        invalidate()
    }

    /// 探测本机硬件是否支持指定编码器真实创建。
    public static func probeHardwareSupport(codec: NNVideoCodec) -> Bool {
        do {
            let enc = try VideoToolboxEncoder(codec: codec, visibleWidth: 320, visibleHeight: 180) { _ in }
            enc.invalidate()
            return true
        } catch {
            return false
        }
    }

    public func requestKeyFrame() {
        lock.lock()
        forceNextKeyFrame = true
        lock.unlock()
    }

    public func updateBitrate(_ newBitrateBps: Int) {
        lock.lock()
        bitrateBps = max(500_000, min(newBitrateBps, 40_000_000))
        if let s = session {
            VTSessionSetProperty(s, key: kVTCompressionPropertyKey_AverageBitRate, value: bitrateBps as CFNumber)
            // 同时收紧瞬时突发码率上限（1.25×/1s），防止弱网降码率后关键帧瞬间撑爆队列
            let peakBytesPerSec = Int(Double(bitrateBps) * 1.25 / 8.0)
            let limits: [NSNumber] = [NSNumber(value: peakBytesPerSec), NSNumber(value: 1)]
            VTSessionSetProperty(s, key: kVTCompressionPropertyKey_DataRateLimits, value: limits as CFArray)
        }
        lock.unlock()
    }

    /// 提交一帧原始 `CVPixelBuffer` 到硬件编码器（内部自动处理 `kVTInvalidSessionErr` 自愈）。
    public func encode(pixelBuffer: CVPixelBuffer, ptsUs: UInt64) {
        lock.lock()
        if session == nil {
            try? createSessionLocked()
        }
        guard let activeSession = session else {
            lock.unlock()
            return
        }
        let shouldForceIdr = forceNextKeyFrame
        forceNextKeyFrame = false
        lock.unlock()

        let pts = CMTime(value: Int64(ptsUs), timescale: 1_000_000)
        let duration = CMTime(value: 1, timescale: CMTimeScale(max(1, fps)))
        var frameProps: [CFString: Any] = [:]
        if shouldForceIdr {
            frameProps[kVTEncodeFrameOptionKey_ForceKeyFrame] = true
        }

        let status = VTCompressionSessionEncodeFrame(
            activeSession,
            imageBuffer: pixelBuffer,
            presentationTimeStamp: pts,
            duration: duration,
            frameProperties: frameProps.isEmpty ? nil : (frameProps as CFDictionary),
            infoFlagsOut: nil
        ) { [weak self] status, _, sampleBuffer in
            guard let self else { return }
            if status == kVTInvalidSessionErr {
                self.recoverSession()
                return
            }
            guard status == noErr, let sb = sampleBuffer else { return }
            self.handleEncodedSample(sb, ptsUs: ptsUs)
        }

        if status == kVTInvalidSessionErr {
            recoverSession()
        }
    }

    public func flush() {
        lock.lock()
        let active = session
        lock.unlock()
        if let active {
            VTCompressionSessionCompleteFrames(active, untilPresentationTimeStamp: .invalid)
        }
    }

    public func invalidate() {
        lock.lock()
        if let s = session {
            VTCompressionSessionInvalidate(s)
            session = nil
        }
        lock.unlock()
    }

    private func recoverSession() {
        lock.lock()
        if let s = session {
            VTCompressionSessionInvalidate(s)
            session = nil
        }
        forceNextKeyFrame = true
        try? createSessionLocked()
        lock.unlock()
    }

    private func createSession() throws {
        lock.lock()
        defer { lock.unlock() }
        try createSessionLocked()
    }

    private func createSessionLocked() throws {
        let codecType: CMVideoCodecType = (codec == .h264_8Bit)
            ? kCMVideoCodecType_H264
            : kCMVideoCodecType_HEVC

        let encoderSpec: [CFString: Any] = [
            kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: true
        ]
        var created: VTCompressionSession?
        let status = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: Int32(codedWidth),
            height: Int32(codedHeight),
            codecType: codecType,
            encoderSpecification: encoderSpec as CFDictionary,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: nil,
            refcon: nil,
            compressionSessionOut: &created
        )
        guard status == noErr, let s = created else {
            throw NSError(domain: "NNRemote.VideoToolboxEncoder", code: Int(status))
        }

        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_AllowOpenGOP, value: kCFBooleanFalse)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_MaxFrameDelayCount, value: 0 as CFNumber)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality, value: kCFBooleanTrue)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: fps as CFNumber)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_AverageBitRate, value: bitrateBps as CFNumber)
        // 按需 IDR，长周期保底（避免无谓频繁大关键帧，同时保留按需切段）
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_MaxKeyFrameInterval, value: (fps * 10) as CFNumber)

        if codec == .h264_8Bit {
            VTSessionSetProperty(s, key: kVTCompressionPropertyKey_ProfileLevel, value: kVTProfileLevel_H264_High_AutoLevel)
        } else {
            VTSessionSetProperty(s, key: kVTCompressionPropertyKey_ProfileLevel, value: kVTProfileLevel_HEVC_Main_AutoLevel)
        }

        VTCompressionSessionPrepareToEncodeFrames(s)
        self.session = s
    }

    private func handleEncodedSample(_ sampleBuffer: CMSampleBuffer, ptsUs: UInt64) {
        let isKeyFrame = Self.isSyncSample(sampleBuffer)
        let isDroppable = Self.isNonReferenceSample(sampleBuffer)
        let kind: NNFrameKind = isKeyFrame ? .idrWithConfig : (isDroppable ? .nonReference : .predicted)

        guard let annexB = Self.extractAnnexB(from: sampleBuffer, codec: codec, includeParamSets: isKeyFrame),
              !annexB.isEmpty else { return }

        lock.lock()
        frameSeq += 1
        if isKeyFrame {
            segmentId += 1
        }
        let currentSeg = max(1, segmentId)
        let currentSeq = frameSeq
        lock.unlock()

        let packet = EncodedFramePacket(
            codec: codec,
            kind: kind,
            segmentId: currentSeg,
            frameSeq: currentSeq,
            ptsUs: ptsUs,
            codedWidth: codedWidth,
            codedHeight: codedHeight,
            visibleWidth: visibleWidth,
            visibleHeight: visibleHeight,
            annexBData: annexB
        )
        onEncoded(packet)
    }

    private static func isSyncSample(_ sb: CMSampleBuffer) -> Bool {
        guard let arr = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: false) as? [[CFString: Any]],
              let first = arr.first else {
            return true
        }
        if let notSync = first[kCMSampleAttachmentKey_NotSync] as? Bool {
            return !notSync
        }
        return true
    }

    /// 严格依据 CoreMedia `IsDependedOnByOthers` 判定：缺少标记时依赖未知，一律返回 false（不可丢）。
    private static func isNonReferenceSample(_ sb: CMSampleBuffer) -> Bool {
        guard let arr = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: false) as? [[CFString: Any]],
              let first = arr.first,
              let depended = first[kCMSampleAttachmentKey_IsDependedOnByOthers] as? Bool else {
            return false
        }
        return !depended
    }

    /// 将 VideoToolbox 输出的 AVCC/HVCC 长度前缀 NAL 转为标准 Annex-B（`00 00 00 01`），IDR 时前置参数集。
    private static func extractAnnexB(
        from sampleBuffer: CMSampleBuffer,
        codec: NNVideoCodec,
        includeParamSets: Bool
    ) -> Data? {
        let startCode: [UInt8] = [0x00, 0x00, 0x00, 0x01]
        var output = Data()

        if includeParamSets, let fmt = CMSampleBufferGetFormatDescription(sampleBuffer) {
            if codec == .h264_8Bit {
                var paramCount: Int = 0
                CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                    fmt, parameterSetIndex: 0,
                    parameterSetPointerOut: nil, parameterSetSizeOut: nil,
                    parameterSetCountOut: &paramCount, nalUnitHeaderLengthOut: nil
                )
                for i in 0..<paramCount {
                    var ptr: UnsafePointer<UInt8>?
                    var size: Int = 0
                    if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        fmt, parameterSetIndex: i,
                        parameterSetPointerOut: &ptr, parameterSetSizeOut: &size,
                        parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil
                    ) == noErr, let ptr, size > 0 {
                        output.append(contentsOf: startCode)
                        output.append(ptr, count: size)
                    }
                }
            } else {
                var paramCount: Int = 0
                CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                    fmt, parameterSetIndex: 0,
                    parameterSetPointerOut: nil, parameterSetSizeOut: nil,
                    parameterSetCountOut: &paramCount, nalUnitHeaderLengthOut: nil
                )
                for i in 0..<paramCount {
                    var ptr: UnsafePointer<UInt8>?
                    var size: Int = 0
                    if CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                        fmt, parameterSetIndex: i,
                        parameterSetPointerOut: &ptr, parameterSetSizeOut: &size,
                        parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil
                    ) == noErr, let ptr, size > 0 {
                        output.append(contentsOf: startCode)
                        output.append(ptr, count: size)
                    }
                }
            }
        }

        guard let blockBuffer = CMSampleBufferGetDataBuffer(sampleBuffer) else { return nil }
        var totalLength: Int = 0
        var dataPointer: UnsafeMutablePointer<Int8>?
        guard CMBlockBufferGetDataPointer(
            blockBuffer, atOffset: 0,
            lengthAtOffsetOut: nil, totalLengthOut: &totalLength,
            dataPointerOut: &dataPointer
        ) == kCMBlockBufferNoErr, let base = dataPointer else { return nil }

        output.reserveCapacity(output.count + totalLength + 32)
        let raw = UnsafeRawPointer(base).assumingMemoryBound(to: UInt8.self)
        var offset = 0
        while offset + 4 <= totalLength {
            let nalLen = (Int(raw[offset]) << 24)
                | (Int(raw[offset + 1]) << 16)
                | (Int(raw[offset + 2]) << 8)
                | Int(raw[offset + 3])
            offset += 4
            guard nalLen > 0, offset + nalLen <= totalLength else { break }
            output.append(contentsOf: startCode)
            output.append(raw.advanced(by: offset), count: nalLen)
            offset += nalLen
        }
        return output
    }
}
