import Foundation
import CoreMedia
import CoreVideo
import VideoToolbox

/// 硬件视频解码器（macOS VideoToolbox）：
/// - 解析 Annex-B 码流中的 H.264 (SPS/PPS) 与 HEVC (VPS/SPS/PPS) 参数集并自动构建格式描述；
/// - 输出 Metal 兼容的 `IOSurface`-backed NV12 `CVPixelBuffer`（零 CPU 回读拷贝）；
/// - 发生 `kVTInvalidSessionErr` 时自动重建解码器并通知上层请求新 IDR。
public final class VideoToolboxDecoder: @unchecked Sendable {
    private let lock = NSLock()
    private var codec: NNVideoCodec = .h264_8Bit
    private var formatDescription: CMVideoFormatDescription?
    private var session: VTDecompressionSession?
    private var lastConfigBytes: Data = Data()

    private let onDecodedFrame: (CVPixelBuffer, UInt64) -> Void
    private let onNeedsKeyFrame: (() -> Void)?
    private let onDecodeTimingMs: ((Double) -> Void)?

    public init(
        onDecodedFrame: @escaping (CVPixelBuffer, UInt64) -> Void,
        onNeedsKeyFrame: (() -> Void)? = nil,
        onDecodeTimingMs: ((Double) -> Void)? = nil
    ) {
        self.onDecodedFrame = onDecodedFrame
        self.onNeedsKeyFrame = onNeedsKeyFrame
        self.onDecodeTimingMs = onDecodeTimingMs
    }

    deinit {
        invalidate()
    }

    /// 输入一帧 Annex-B 编码数据并交由 VideoToolbox 硬件解码（单遍扫描直写 `CMBlockBuffer`，消除 3 次整帧内存拷贝）。
    public func decode(annexB: Data, codec: NNVideoCodec, ptsUs: UInt64) {
        annexB.withUnsafeBytes { rawBuf in
            guard let basePtr = rawBuf.bindMemory(to: UInt8.self).baseAddress, rawBuf.count > 0 else {
                return
            }
            decodeRaw(basePtr: basePtr, count: rawBuf.count, codec: codec, ptsUs: ptsUs)
        }
    }

    private func decodeRaw(
        basePtr: UnsafePointer<UInt8>,
        count: Int,
        codec: NNVideoCodec,
        ptsUs: UInt64
    ) {
        var paramRanges: [(start: Int, len: Int)] = []
        var sliceRanges: [(start: Int, len: Int)] = []
        paramRanges.reserveCapacity(3)
        sliceRanges.reserveCapacity(4)

        Self.scanAnnexBNalus(basePtr: basePtr, count: count) { start, len in
            guard len > 0 else { return }
            let firstByte = basePtr[start]
            if codec == .h264_8Bit {
                let nalType = firstByte & 0x1F
                if nalType == 7 || nalType == 8 { // SPS / PPS
                    paramRanges.append((start, len))
                } else if nalType != 6 && nalType != 9 { // 非 SEI / AUD
                    sliceRanges.append((start, len))
                }
            } else {
                let nalType = (firstByte >> 1) & 0x3F
                if nalType == 32 || nalType == 33 || nalType == 34 { // VPS / SPS / PPS
                    paramRanges.append((start, len))
                } else if nalType != 35 && nalType != 39 && nalType != 40 {
                    sliceRanges.append((start, len))
                }
            }
        }

        guard !sliceRanges.isEmpty || !paramRanges.isEmpty else { return }

        lock.lock()
        if !paramRanges.isEmpty {
            let totalParamLen = paramRanges.reduce(0) { $0 + $1.len }
            var joinedConfig = Data()
            joinedConfig.reserveCapacity(totalParamLen)
            for r in paramRanges {
                joinedConfig.append(basePtr.advanced(by: r.start), count: r.len)
            }
            if joinedConfig != lastConfigBytes || self.codec != codec || session == nil {
                self.codec = codec
                self.lastConfigBytes = joinedConfig
                let paramSets = paramRanges.map { Data(bytes: basePtr.advanced(by: $0.start), count: $0.len) }
                rebuildSessionLocked(codec: codec, paramSets: paramSets)
            }
        }
        guard let activeSession = session, let fmt = formatDescription, !sliceRanges.isEmpty else {
            lock.unlock()
            return
        }
        lock.unlock()

        // 单遍计算 AVCC/HVCC 总长度并直写预分配 CMBlockBuffer（零中间 [UInt8] / Data 拷贝）
        var totalLen = 0
        for r in sliceRanges {
            totalLen += 4 + r.len
        }

        var blockBuffer: CMBlockBuffer?
        let createStatus = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: totalLen,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: totalLen,
            flags: kCMBlockBufferAssureMemoryNowFlag,
            blockBufferOut: &blockBuffer
        )
        guard createStatus == kCMBlockBufferNoErr, let bb = blockBuffer else { return }

        var dstRaw: UnsafeMutablePointer<Int8>?
        var dstLen = 0
        let ptrStatus = CMBlockBufferGetDataPointer(
            bb,
            atOffset: 0,
            lengthAtOffsetOut: &dstLen,
            totalLengthOut: nil,
            dataPointerOut: &dstRaw
        )
        guard ptrStatus == kCMBlockBufferNoErr, let dstBase = dstRaw, dstLen >= totalLen else { return }

        let dstU8 = UnsafeMutableRawPointer(dstBase).assumingMemoryBound(to: UInt8.self)
        var writeOff = 0
        for r in sliceRanges {
            let len32 = UInt32(r.len)
            dstU8[writeOff] = UInt8((len32 >> 24) & 0xFF)
            dstU8[writeOff + 1] = UInt8((len32 >> 16) & 0xFF)
            dstU8[writeOff + 2] = UInt8((len32 >> 8) & 0xFF)
            dstU8[writeOff + 3] = UInt8(len32 & 0xFF)
            writeOff += 4
            memcpy(dstU8.advanced(by: writeOff), basePtr.advanced(by: r.start), r.len)
            writeOff += r.len
        }

        var sampleBuffer: CMSampleBuffer?
        var timing = CMSampleTimingInfo(
            duration: .invalid,
            presentationTimeStamp: CMTime(value: Int64(ptsUs), timescale: 1_000_000),
            decodeTimeStamp: .invalid
        )
        var sampleSize = totalLen
        let sbStatus = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: bb,
            formatDescription: fmt,
            sampleCount: 1,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &sampleSize,
            sampleBufferOut: &sampleBuffer
        )
        guard sbStatus == noErr, let sb = sampleBuffer else { return }

        var infoFlags = VTDecodeInfoFlags()
        let submitNs = DispatchTime.now().uptimeNanoseconds
        let decodeStatus = VTDecompressionSessionDecodeFrame(
            activeSession,
            sampleBuffer: sb,
            flags: [._EnableAsynchronousDecompression],
            infoFlagsOut: &infoFlags
        ) { [weak self] status, _, imageBuffer, _, _ in
            guard let self else { return }
            if status == kVTInvalidSessionErr {
                self.invalidate()
                self.onNeedsKeyFrame?()
                return
            }
            guard status == noErr, let pixelBuffer = imageBuffer else { return }
            let elapsedMs = Double(DispatchTime.now().uptimeNanoseconds &- submitNs) / 1_000_000.0
            self.onDecodeTimingMs?(elapsedMs)
            self.onDecodedFrame(pixelBuffer, ptsUs)
        }

        if decodeStatus == kVTInvalidSessionErr {
            invalidate()
            onNeedsKeyFrame?()
        }
    }

    public func waitForAsynchronousFrames() {
        lock.lock()
        let active = session
        lock.unlock()
        if let active {
            VTDecompressionSessionWaitForAsynchronousFrames(active)
        }
    }

    public func invalidate() {
        lock.lock()
        if let s = session {
            VTDecompressionSessionInvalidate(s)
            session = nil
        }
        formatDescription = nil
        lastConfigBytes = Data()
        lock.unlock()
    }

    private func rebuildSessionLocked(codec: NNVideoCodec, paramSets: [Data]) {
        if let s = session {
            VTDecompressionSessionInvalidate(s)
            session = nil
        }
        formatDescription = nil

        var fmtOut: CMVideoFormatDescription?
        let status: OSStatus = withParamSetPointers(paramSets) { pointers, sizes in
            if codec == .h264_8Bit {
                return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    allocator: kCFAllocatorDefault,
                    parameterSetCount: pointers.count,
                    parameterSetPointers: pointers,
                    parameterSetSizes: sizes,
                    nalUnitHeaderLength: 4,
                    formatDescriptionOut: &fmtOut
                )
            } else {
                return CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    allocator: kCFAllocatorDefault,
                    parameterSetCount: pointers.count,
                    parameterSetPointers: pointers,
                    parameterSetSizes: sizes,
                    nalUnitHeaderLength: 4,
                    extensions: nil,
                    formatDescriptionOut: &fmtOut
                )
            }
        }

        guard status == noErr, let fmt = fmtOut else { return }
        formatDescription = fmt

        let destAttrs: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            kCVPixelBufferMetalCompatibilityKey: true,
            kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary
        ]
        var created: VTDecompressionSession?
        let decStatus = VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            formatDescription: fmt,
            decoderSpecification: nil,
            imageBufferAttributes: destAttrs as CFDictionary,
            outputCallback: nil,
            decompressionSessionOut: &created
        )
        if decStatus == noErr, let s = created {
            VTSessionSetProperty(s, key: kVTDecompressionPropertyKey_RealTime, value: kCFBooleanTrue)
            VTSessionSetProperty(s, key: kVTDecompressionPropertyKey_MaximizePowerEfficiency, value: kCFBooleanFalse)
            session = s
        }
    }

    private func withParamSetPointers<R>(
        _ paramSets: [Data],
        body: ([UnsafePointer<UInt8>], [Int]) -> R
    ) -> R {
        // 拷贝到稳定堆内存确保在 VideoToolbox 构建期间地址不移动
        let copies = paramSets.map { data -> UnsafeMutablePointer<UInt8> in
            let ptr = UnsafeMutablePointer<UInt8>.allocate(capacity: data.count)
            data.copyBytes(to: ptr, count: data.count)
            return ptr
        }
        defer {
            for (i, ptr) in copies.enumerated() {
                ptr.deinitialize(count: paramSets[i].count)
                ptr.deallocate()
            }
        }
        let constPtrs = copies.map { UnsafePointer($0) }
        let sizes = paramSets.map { $0.count }
        return body(constPtrs, sizes)
    }

    /// 零拷贝指针级 Annex-B 起始码扫描（直接回调每个 NALU 的 `(offset, length)` 范围）。
    private static func scanAnnexBNalus(
        basePtr: UnsafePointer<UInt8>,
        count: Int,
        visit: (Int, Int) -> Void
    ) {
        @inline(__always)
        func findStartCode(from start: Int) -> (pos: Int, len: Int)? {
            var j = start
            while j + 2 < count {
                if basePtr[j] == 0x00 && basePtr[j + 1] == 0x00 {
                    if j + 3 < count && basePtr[j + 2] == 0x00 && basePtr[j + 3] == 0x01 {
                        return (j, 4)
                    }
                    if basePtr[j + 2] == 0x01 {
                        return (j, 3)
                    }
                }
                j += 1
            }
            return nil
        }

        guard let first = findStartCode(from: 0) else { return }
        var i = first.pos + first.len
        while i < count {
            if let next = findStartCode(from: i) {
                if next.pos > i {
                    visit(i, next.pos - i)
                }
                i = next.pos + next.len
            } else {
                visit(i, count - i)
                break
            }
        }
    }

    public static func splitAnnexBNalus(_ data: Data) -> [Data] {
        var result: [Data] = []
        data.withUnsafeBytes { raw in
            guard let base = raw.bindMemory(to: UInt8.self).baseAddress, raw.count > 0 else { return }
            scanAnnexBNalus(basePtr: base, count: raw.count) { start, len in
                result.append(Data(bytes: base.advanced(by: start), count: len))
            }
        }
        return result
    }
}
