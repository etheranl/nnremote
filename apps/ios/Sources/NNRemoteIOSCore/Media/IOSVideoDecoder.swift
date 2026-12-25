import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox

/// iOS VideoToolbox 零拷贝低延迟硬件解码器（支持 H.264 8-bit 必选底线与 HEVC 8-bit Main）：
/// - 将 Annex-B 参数集与 Slice 转为 AVCC/HVCC 喂入硬件解码管线；
/// - 输出 `IOSurface` 支撑的 Metal 兼容 NV12 `CVPixelBuffer`，直连 `CVMetalTextureCache`。
public final class IOSVideoDecoder {
    private var session: VTDecompressionSession?
    private var formatDesc: CMVideoFormatDescription?
    private var activeCodec: NNIOSVideoCodec?
    private var sps: Data?
    private var pps: Data?
    private var vps: Data?

    private let onDecoded: (CVPixelBuffer, UInt64) -> Void
    private let onNeedsKeyFrame: () -> Void
    private let queue = DispatchQueue(label: "dev.nnremote.ios.vtdecoder", qos: .userInteractive)

    public init(
        onDecoded: @escaping (CVPixelBuffer, UInt64) -> Void,
        onNeedsKeyFrame: @escaping () -> Void
    ) {
        self.onDecoded = onDecoded
        self.onNeedsKeyFrame = onNeedsKeyFrame
    }

    public func decode(annexB: Data, codec: NNIOSVideoCodec, ptsUs: UInt64) {
        queue.async { [weak self] in
            self?.decodeSync(annexB: annexB, codec: codec, ptsUs: ptsUs)
        }
    }

    public func invalidate() {
        queue.sync {
            if let s = session {
                VTDecompressionSessionInvalidate(s)
                session = nil
            }
            formatDesc = nil
            sps = nil
            pps = nil
            vps = nil
        }
    }

    private func decodeSync(annexB: Data, codec: NNIOSVideoCodec, ptsUs: UInt64) {
        if activeCodec != codec {
            if let s = session { VTDecompressionSessionInvalidate(s) }
            session = nil
            formatDesc = nil
            sps = nil; pps = nil; vps = nil
            activeCodec = codec
        }

        annexB.withUnsafeBytes { rawBuf in
            guard let basePtr = rawBuf.bindMemory(to: UInt8.self).baseAddress, rawBuf.count > 0 else {
                return
            }

            var paramChanged = false
            var sliceRanges: [(start: Int, len: Int)] = []
            sliceRanges.reserveCapacity(4)

            scanAnnexBNals(basePtr: basePtr, count: rawBuf.count) { start, len in
                guard len > 0 else { return }
                let firstByte = basePtr[start]
                switch codec {
                case .h264_8Bit:
                    let nalType = firstByte & 0x1F
                    if nalType == 7 {
                        let nal = Data(bytes: basePtr.advanced(by: start), count: len)
                        if sps != nal { sps = nal; paramChanged = true }
                    } else if nalType == 8 {
                        let nal = Data(bytes: basePtr.advanced(by: start), count: len)
                        if pps != nal { pps = nal; paramChanged = true }
                    } else if nalType == 1 || nalType == 5 {
                        sliceRanges.append((start, len))
                    }
                case .hevc8BitMain:
                    let nalType = (firstByte >> 1) & 0x3F
                    if nalType == 32 {
                        let nal = Data(bytes: basePtr.advanced(by: start), count: len)
                        if vps != nal { vps = nal; paramChanged = true }
                    } else if nalType == 33 {
                        let nal = Data(bytes: basePtr.advanced(by: start), count: len)
                        if sps != nal { sps = nal; paramChanged = true }
                    } else if nalType == 34 {
                        let nal = Data(bytes: basePtr.advanced(by: start), count: len)
                        if pps != nal { pps = nal; paramChanged = true }
                    } else if nalType <= 31 {
                        sliceRanges.append((start, len))
                    }
                }
            }

            if paramChanged || session == nil {
                rebuildSession(codec: codec)
            }

            guard let session, let formatDesc, !sliceRanges.isEmpty else {
                if session == nil { onNeedsKeyFrame() }
                return
            }

            // 单遍计算 AVCC/HVCC 总长度并直接写入 CMBlockBuffer 内存，消除中间 Data/[UInt8] 拷贝
            var count = 0
            for r in sliceRanges {
                count += 4 + r.len
            }

            var blockBuf: CMBlockBuffer?
            let st1 = CMBlockBufferCreateWithMemoryBlock(
                allocator: kCFAllocatorDefault,
                memoryBlock: nil,
                blockLength: count,
                blockAllocator: kCFAllocatorDefault,
                customBlockSource: nil,
                offsetToData: 0,
                dataLength: count,
                flags: kCMBlockBufferAssureMemoryNowFlag,
                blockBufferOut: &blockBuf
            )
            guard st1 == noErr, let blockBuf else { return }

            var dstRaw: UnsafeMutablePointer<Int8>?
            var dstLen = 0
            guard CMBlockBufferGetDataPointer(
                blockBuf,
                atOffset: 0,
                lengthAtOffsetOut: &dstLen,
                totalLengthOut: nil,
                dataPointerOut: &dstRaw
            ) == noErr, let dstBase = dstRaw, dstLen >= count else { return }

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

            var sampleBuf: CMSampleBuffer?
            var timing = CMSampleTimingInfo(
                duration: CMTime.invalid,
                presentationTimeStamp: CMTime(value: CMTimeValue(ptsUs), timescale: 1_000_000),
                decodeTimeStamp: CMTime.invalid
            )
            var sampleSize = count
            guard CMSampleBufferCreateReady(
                allocator: kCFAllocatorDefault,
                dataBuffer: blockBuf,
                formatDescription: formatDesc,
                sampleCount: 1,
                sampleTimingEntryCount: 1,
                sampleTimingArray: &timing,
                sampleSizeEntryCount: 1,
                sampleSizeArray: &sampleSize,
                sampleBufferOut: &sampleBuf
            ) == noErr, let sampleBuf else { return }

            var infoFlags = VTDecodeInfoFlags()
            let decStatus = VTDecompressionSessionDecodeFrame(
                session,
                sampleBuffer: sampleBuf,
                flags: [._1xRealTimePlayback],
                infoFlagsOut: &infoFlags
            ) { [weak self] status, _, imageBuffer, pts, _ in
                guard status == noErr, let pb = imageBuffer else { return }
                let outPts = UInt64(max(0, pts.value))
                self?.onDecoded(pb, outPts)
            }
            if decStatus != noErr {
                onNeedsKeyFrame()
            }
        }
    }

    private func rebuildSession(codec: NNIOSVideoCodec) {
        if let s = session {
            VTDecompressionSessionInvalidate(s)
            session = nil
        }
        formatDesc = nil

        var desc: CMVideoFormatDescription?
        let st: OSStatus
        switch codec {
        case .h264_8Bit:
            guard let sps, let pps else { return }
            st = sps.withUnsafeBytes { spsRaw in
                pps.withUnsafeBytes { ppsRaw in
                    let ptrs: [UnsafePointer<UInt8>] = [
                        spsRaw.bindMemory(to: UInt8.self).baseAddress!,
                        ppsRaw.bindMemory(to: UInt8.self).baseAddress!
                    ]
                    let sizes = [sps.count, pps.count]
                    return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                        allocator: kCFAllocatorDefault,
                        parameterSetCount: 2,
                        parameterSetPointers: ptrs,
                        parameterSetSizes: sizes,
                        nalUnitHeaderLength: 4,
                        formatDescriptionOut: &desc
                    )
                }
            }
        case .hevc8BitMain:
            guard let vps, let sps, let pps else { return }
            st = vps.withUnsafeBytes { vpsRaw in
                sps.withUnsafeBytes { spsRaw in
                    pps.withUnsafeBytes { ppsRaw in
                        let ptrs: [UnsafePointer<UInt8>] = [
                            vpsRaw.bindMemory(to: UInt8.self).baseAddress!,
                            spsRaw.bindMemory(to: UInt8.self).baseAddress!,
                            ppsRaw.bindMemory(to: UInt8.self).baseAddress!
                        ]
                        let sizes = [vps.count, sps.count, pps.count]
                        return CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                            allocator: kCFAllocatorDefault,
                            parameterSetCount: 3,
                            parameterSetPointers: ptrs,
                            parameterSetSizes: sizes,
                            nalUnitHeaderLength: 4,
                            extensions: nil,
                            formatDescriptionOut: &desc
                        )
                    }
                }
            }
        }
        guard st == noErr, let desc else { return }
        formatDesc = desc

        let attrs: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            kCVPixelBufferMetalCompatibilityKey: true
        ]
        var newSession: VTDecompressionSession?
        if VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            formatDescription: desc,
            decoderSpecification: nil,
            imageBufferAttributes: attrs as CFDictionary,
            outputCallback: nil,
            decompressionSessionOut: &newSession
        ) == noErr, let newSession {
            VTSessionSetProperty(newSession, key: kVTDecompressionPropertyKey_RealTime, value: kCFBooleanTrue)
            session = newSession
        }
    }

    private func scanAnnexBNals(
        basePtr: UnsafePointer<UInt8>,
        count: Int,
        visit: (Int, Int) -> Void
    ) {
        var i = 0
        var nalStart: Int?

        while i < count {
            var startCodeLen = 0
            if i + 3 < count && basePtr[i] == 0 && basePtr[i + 1] == 0 && basePtr[i + 2] == 0 && basePtr[i + 3] == 1 {
                startCodeLen = 4
            } else if i + 2 < count && basePtr[i] == 0 && basePtr[i + 1] == 0 && basePtr[i + 2] == 1 {
                startCodeLen = 3
            }
            if startCodeLen > 0 {
                if let s = nalStart, s < i {
                    visit(s, i - s)
                }
                i += startCodeLen
                nalStart = i
            } else {
                i += 1
            }
        }
        if let s = nalStart, s < count {
            visit(s, count - s)
        }
    }

    deinit {
        invalidate()
    }
}
