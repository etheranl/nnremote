import Foundation
import CoreMedia
import CoreVideo
import VideoToolbox

/// 硬件视频解码器（macOS VideoToolbox）：
/// - 按编码格式与配置代分别缓存 H.264 (SPS/PPS) 与 HEVC (VPS/SPS/PPS) 参数集，禁止跨代拼接，且单帧附带部分参数集（如独立 PPS）时不破坏当前会话；
/// - 先成功构造新 FormatDescription 与新 VTDecompressionSession 再原子替换旧会话；
/// - 输出 Metal 兼容的 `IOSurface`-backed `CVPixelBuffer`（零 CPU 回读拷贝）；
/// - 发生 `kVTInvalidSessionErr` 等错误时自动重置会话并通知上层请求新 IDR。
public final class VideoToolboxDecoder: @unchecked Sendable {
    public static var supportsHardwareHEVC: Bool { VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC) }

    /// 根据目标编解码档位返回对应的 Metal 兼容双平面 `CVPixelBuffer` 输出格式（视频范围）。
    public static func preferredOutputPixelFormat(for codec: NNVideoCodec) -> OSType {
        switch codec {
        case .h264_8Bit, .hevc8BitMain:
            return kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange   // '420v'
        case .hevc10BitMain10:
            return kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange  // 'x420'
        case .hevc8Bit444:
            return kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange   // '444v'
        case .hevc10Bit444:
            return kCVPixelFormatType_444YpCbCr10BiPlanarVideoRange  // 'x444'
        }
    }

    private static let probeLock = NSLock()
    private static var cachedMain10DecodeSupport: Bool?
    private static var cached4448BitDecodeSupport: Bool?
    private static var cached44410BitDecodeSupport: Bool?

    /// 真机硬解探测（§6.4.1）：用合法 Annex-B HEVC 参数集 + IDR 样本，以
    /// `RequireHardwareAcceleratedVideoDecoder` 试建 `VTDecompressionSession`，
    /// 校验 `UsingHardwareAcceleratedVideoDecoder == true` 且实际解出目标像素格式首帧。
    public static func probeHardwareDecode(
        codec: NNVideoCodec,
        sampleAnnexB: Data? = nil
    ) -> Bool {
        guard codec.isHevc else { return true }
        guard VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC) else { return false }

        if sampleAnnexB == nil {
            probeLock.lock()
            let cached: Bool? = switch codec {
            case .hevc10BitMain10: cachedMain10DecodeSupport
            case .hevc8Bit444: cached4448BitDecodeSupport
            case .hevc10Bit444: cached44410BitDecodeSupport
            default: nil
            }
            probeLock.unlock()
            if let cached { return cached }
        }

        let probeStream: Data?
        if let provided = sampleAnnexB {
            probeStream = provided
        } else {
            probeStream = Self.synthesizeProbeIdrSample(codec: codec)
        }
        guard let annexB = probeStream, !annexB.isEmpty else {
            return false
        }

        let expectedFormat = preferredOutputPixelFormat(for: codec)
        let ok = verifyHardwareDecodeOnce(annexB: annexB, codec: codec, expectedPixelFormat: expectedFormat)

        if sampleAnnexB == nil {
            probeLock.lock()
            switch codec {
            case .hevc10BitMain10: cachedMain10DecodeSupport = ok
            case .hevc8Bit444: cached4448BitDecodeSupport = ok
            case .hevc10Bit444: cached44410BitDecodeSupport = ok
            default: break
            }
            probeLock.unlock()
        }
        return ok
    }

    /// 供真机/测试验证给定真实 HEVC Annex-B IDR 样本能否走纯硬解并输出预期像素格式（`x420` / `444v` / `x444`）。
    public static func verifyHardwareDecodeOnce(
        annexB: Data,
        codec: NNVideoCodec,
        expectedPixelFormat: OSType
    ) -> Bool {
        let nalus = splitAnnexBNalus(annexB)
        var vps: [Data] = []
        var sps: [Data] = []
        var pps: [Data] = []
        var slices: [Data] = []
        for n in nalus {
            guard let b0 = n.first else { continue }
            let ty = (b0 >> 1) & 0x3F
            if ty == 32 { vps.append(n) }
            else if ty == 33 { sps.append(n) }
            else if ty == 34 { pps.append(n) }
            else if ty <= 31 && n.count >= 2 { slices.append(n) }
        }
        guard !vps.isEmpty, !sps.isEmpty, !pps.isEmpty, !slices.isEmpty else { return false }
        let paramSets = vps + sps + pps
        var fmtOut: CMVideoFormatDescription?
        let copies = paramSets.map { data -> UnsafeMutablePointer<UInt8> in
            let p = UnsafeMutablePointer<UInt8>.allocate(capacity: data.count)
            data.copyBytes(to: p, count: data.count)
            return p
        }
        defer {
            for (i, p) in copies.enumerated() {
                p.deinitialize(count: paramSets[i].count)
                p.deallocate()
            }
        }
        let status = CMVideoFormatDescriptionCreateFromHEVCParameterSets(
            allocator: kCFAllocatorDefault,
            parameterSetCount: paramSets.count,
            parameterSetPointers: copies.map { UnsafePointer($0) },
            parameterSetSizes: paramSets.map { $0.count },
            nalUnitHeaderLength: 4,
            extensions: nil,
            formatDescriptionOut: &fmtOut
        )
        guard status == noErr, let fmt = fmtOut else { return false }

        let decSpec: [CFString: Any] = [
            kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder: kCFBooleanTrue!
        ]
        let destAttrs: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: expectedPixelFormat,
            kCVPixelBufferMetalCompatibilityKey: true,
            kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary
        ]
        var sessionOpt: VTDecompressionSession?
        let createSt = VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            formatDescription: fmt,
            decoderSpecification: decSpec as CFDictionary,
            imageBufferAttributes: destAttrs as CFDictionary,
            outputCallback: nil,
            decompressionSessionOut: &sessionOpt
        )
        guard createSt == noErr, let s = sessionOpt else { return false }
        defer { VTDecompressionSessionInvalidate(s) }

        var hwVal: CFTypeRef?
        let propSt = withUnsafeMutablePointer(to: &hwVal) { ptr in
            VTSessionCopyProperty(
                s,
                key: kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder,
                allocator: kCFAllocatorDefault,
                valueOut: UnsafeMutableRawPointer(ptr)
            )
        }
        guard propSt == noErr, let cfBool = hwVal,
              CFGetTypeID(cfBool) == CFBooleanGetTypeID(),
              CFBooleanGetValue(unsafeBitCast(cfBool, to: CFBoolean.self)) else {
            return false
        }

        // 构造 HVCC 帧样本并同步解码 1 帧，核实真实输出像素格式
        var totalLen = 0
        for sl in slices { totalLen += 4 + sl.count }
        var bbOpt: CMBlockBuffer?
        guard CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: totalLen,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: totalLen,
            flags: kCMBlockBufferAssureMemoryNowFlag,
            blockBufferOut: &bbOpt
        ) == kCMBlockBufferNoErr, let bb = bbOpt else { return false }

        var rawPtr: UnsafeMutablePointer<Int8>?
        var rawLen = 0
        guard CMBlockBufferGetDataPointer(bb, atOffset: 0, lengthAtOffsetOut: &rawLen, totalLengthOut: nil, dataPointerOut: &rawPtr) == kCMBlockBufferNoErr,
              let base = rawPtr, rawLen >= totalLen else { return false }
        let dstU8 = UnsafeMutableRawPointer(base).assumingMemoryBound(to: UInt8.self)
        var off = 0
        for sl in slices {
            let l = UInt32(sl.count)
            dstU8[off] = UInt8((l >> 24) & 0xFF)
            dstU8[off + 1] = UInt8((l >> 16) & 0xFF)
            dstU8[off + 2] = UInt8((l >> 8) & 0xFF)
            dstU8[off + 3] = UInt8(l & 0xFF)
            off += 4
            sl.copyBytes(to: dstU8.advanced(by: off), count: sl.count)
            off += sl.count
        }

        var sbOpt: CMSampleBuffer?
        var timing = CMSampleTimingInfo(duration: .invalid, presentationTimeStamp: CMTime(value: 0, timescale: 1_000_000), decodeTimeStamp: .invalid)
        var sampleSize = totalLen
        guard CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: bb,
            formatDescription: fmt,
            sampleCount: 1,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &sampleSize,
            sampleBufferOut: &sbOpt
        ) == noErr, let sb = sbOpt else { return false }

        var decodedFormat: OSType = 0
        var infoFlags = VTDecodeInfoFlags()
        let decSt = VTDecompressionSessionDecodeFrame(s, sampleBuffer: sb, flags: [], infoFlagsOut: &infoFlags) { st, flags, img, _, _ in
            if st == noErr, !flags.contains(.frameDropped), let pb = img {
                decodedFormat = CVPixelBufferGetPixelFormatType(pb)
            }
        }
        guard decSt == noErr else { return false }
        VTDecompressionSessionWaitForAsynchronousFrames(s)
        return decodedFormat == expectedPixelFormat
    }

    /// 用本机 VideoToolbox 编码 1 帧标准 4K IDR 样本供控制端硬解探针实测（仅用于生成合法测试比特流，解码端严格要求独立硬解）。
    private static func synthesizeProbeIdrSample(codec: NNVideoCodec) -> Data? {
        let width = 3840
        let height = 2160
        let srcFormat = preferredOutputPixelFormat(for: codec)
        var pbOpt: CVPixelBuffer?
        let attrs: [CFString: Any] = [
            kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary
        ]
        guard CVPixelBufferCreate(kCFAllocatorDefault, width, height, srcFormat, attrs as CFDictionary, &pbOpt) == kCVReturnSuccess,
              let pb = pbOpt else { return nil }
        CVPixelBufferLockBaseAddress(pb, [])
        if CVPixelBufferIsPlanar(pb) {
            for plane in 0..<CVPixelBufferGetPlaneCount(pb) {
                if let ptr = CVPixelBufferGetBaseAddressOfPlane(pb, plane) {
                    let h = CVPixelBufferGetHeightOfPlane(pb, plane)
                    let bpr = CVPixelBufferGetBytesPerRowOfPlane(pb, plane)
                    memset(ptr, plane == 0 ? 0x20 : 0x80, h * bpr)
                }
            }
        }
        CVPixelBufferUnlockBaseAddress(pb, [])

        var outData: Data?
        let sem = DispatchSemaphore(value: 0)
        guard let enc = try? VideoToolboxEncoder(
            codec: codec,
            visibleWidth: width,
            visibleHeight: height,
            bitrateBps: 20_000_000,
            fps: 60,
            onEncoded: { pkt in
                if pkt.kind == .idrWithConfig && outData == nil {
                    outData = pkt.annexBData
                    sem.signal()
                }
            }
        ) else { return nil }
        enc.requestKeyFrame()
        enc.encode(pixelBuffer: pb, ptsUs: 1000)
        enc.flush()
        _ = sem.wait(timeout: .now() + .seconds(2))
        enc.invalidate()
        return outData
    }

    private final class Completion {
        private let lock = NSLock()
        private var block: ((CVPixelBuffer?, Double) -> Void)?
        init(_ block: @escaping (CVPixelBuffer?, Double) -> Void) { self.block = block }
        func resolve(_ frame: CVPixelBuffer?, _ elapsed: Double) {
            let callback = lock.withLock {
                let current = block
                block = nil
                return current
            }
            callback?(frame, elapsed)
        }
    }

    private let lock = NSLock()
    private var codec: NNVideoCodec = .h264_8Bit
    private var activeConfigGen: UInt32?
    private var activeVPS: [Data] = []
    private var activeSPS: [Data] = []
    private var activePPS: [Data] = []
    private var formatDescription: CMVideoFormatDescription?
    private var session: VTDecompressionSession?
    private var lastConfigBytes: Data = Data()
    private var _lastErrorStatus: OSStatus = noErr
    private var _lastErrorStage: String = ""

    public var lastErrorStatus: OSStatus { lock.withLock { _lastErrorStatus } }
    public var lastErrorStage: String { lock.withLock { _lastErrorStage } }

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
    public func decode(annexB: Data, codec: NNVideoCodec, ptsUs: UInt64, configGen: UInt32? = nil) {
        submit(annexB, codec: codec, ptsUs: ptsUs, configGen: configGen) { [weak self] pb, ms in
            guard let self else { return }
            guard let pb else {
                self.onNeedsKeyFrame?()
                return
            }
            self.onDecodeTimingMs?(ms)
            self.onDecodedFrame(pb, ptsUs)
        }
    }

    public func decode(_ frame: NNReceivedVideoFrame, completion: @escaping (NNVideoFrameID, CVPixelBuffer?, Double) -> Void) {
        let id = NNVideoFrameID(frame)
        // 不在异步回调里保留压缩帧或 C 借用缓冲。
        submit(frame.data, codec: frame.codec, ptsUs: frame.ptsUs, configGen: frame.codecConfigGen) { pb, ms in
            completion(id, pb, ms)
        }
    }

    private func submit(
        _ data: Data,
        codec: NNVideoCodec,
        ptsUs: UInt64,
        configGen: UInt32?,
        completion: @escaping (CVPixelBuffer?, Double) -> Void
    ) {
        let once = Completion(completion)
        let submitted = data.withUnsafeBytes { rawBuf -> Bool in
            guard let base = rawBuf.bindMemory(to: UInt8.self).baseAddress,
                  !rawBuf.isEmpty, ptsUs <= Int64.max else { return false }
            return decodeRaw(
                basePtr: base,
                count: rawBuf.count,
                codec: codec,
                ptsUs: ptsUs,
                configGen: configGen,
                completion: once.resolve
            )
        }
        if !submitted { once.resolve(nil, 0) }
    }

    private func decodeRaw(
        basePtr: UnsafePointer<UInt8>,
        count: Int,
        codec: NNVideoCodec,
        ptsUs: UInt64,
        configGen: UInt32?,
        completion: @escaping (CVPixelBuffer?, Double) -> Void
    ) -> Bool {
        var vpsRanges: [(start: Int, len: Int)] = []
        var spsRanges: [(start: Int, len: Int)] = []
        var ppsRanges: [(start: Int, len: Int)] = []
        var sliceRanges: [(start: Int, len: Int)] = []
        sliceRanges.reserveCapacity(4)

        Self.scanAnnexBNalus(basePtr: basePtr, count: count) { start, len in
            guard len > 0 else { return }
            let firstByte = basePtr[start]
            if codec == .h264_8Bit {
                let nalType = firstByte & 0x1F
                if nalType == 7 {
                    spsRanges.append((start, len))
                } else if nalType == 8 {
                    ppsRanges.append((start, len))
                } else if (1...5).contains(nalType) {
                    sliceRanges.append((start, len))
                }
            } else {
                let nalType = (firstByte >> 1) & 0x3F
                if nalType == 32 {
                    vpsRanges.append((start, len))
                } else if nalType == 33 {
                    spsRanges.append((start, len))
                } else if nalType == 34 {
                    ppsRanges.append((start, len))
                } else if nalType <= 31 && len >= 2 {
                    sliceRanges.append((start, len))
                }
            }
        }

        let hasAnyParam = !vpsRanges.isEmpty || !spsRanges.isEmpty || !ppsRanges.isEmpty
        guard !sliceRanges.isEmpty || hasAnyParam else { return false }

        var oldSessionToInvalidate: VTDecompressionSession?
        lock.lock()
        // 切换编码或配置代时清空上一代缓存参数集，严禁跨代拼接 VPS/SPS/PPS。
        if self.codec != codec || (configGen != nil && activeConfigGen != nil && configGen != activeConfigGen) {
            activeVPS.removeAll(keepingCapacity: true)
            activeSPS.removeAll(keepingCapacity: true)
            activePPS.removeAll(keepingCapacity: true)
            lastConfigBytes = Data()
            if let old = session {
                oldSessionToInvalidate = old
                session = nil
            }
            formatDescription = nil
            self.codec = codec
        }
        if let cg = configGen {
            activeConfigGen = cg
        }

        if !vpsRanges.isEmpty {
            activeVPS = vpsRanges.map { Data(bytes: basePtr.advanced(by: $0.start), count: $0.len) }
        }
        if !spsRanges.isEmpty {
            activeSPS = spsRanges.map { Data(bytes: basePtr.advanced(by: $0.start), count: $0.len) }
        }
        if !ppsRanges.isEmpty {
            activePPS = ppsRanges.map { Data(bytes: basePtr.advanced(by: $0.start), count: $0.len) }
        }

        if hasAnyParam || session == nil {
            let completeSets: [Data]?
            if codec == .h264_8Bit {
                completeSets = (!activeSPS.isEmpty && !activePPS.isEmpty) ? (activeSPS + activePPS) : nil
            } else {
                completeSets = (!activeVPS.isEmpty && !activeSPS.isEmpty && !activePPS.isEmpty)
                    ? (activeVPS + activeSPS + activePPS)
                    : nil
            }

            if let paramSets = completeSets {
                var joinedConfig = Data()
                for ps in paramSets {
                    withUnsafeBytes(of: UInt32(ps.count).bigEndian) { joinedConfig.append(contentsOf: $0) }
                    joinedConfig.append(ps)
                }
                if joinedConfig != lastConfigBytes || self.codec != codec || session == nil {
                    if let replaced = rebuildSessionLocked(codec: codec, paramSets: paramSets, joinedConfig: joinedConfig) {
                        if let prev = oldSessionToInvalidate {
                            VTDecompressionSessionInvalidate(prev)
                        }
                        oldSessionToInvalidate = replaced
                    }
                }
            }
        }
        guard let activeSession = session, let fmt = formatDescription, self.codec == codec else {
            lock.unlock()
            if let old = oldSessionToInvalidate { VTDecompressionSessionInvalidate(old) }
            return false
        }
        lock.unlock()
        if let old = oldSessionToInvalidate { VTDecompressionSessionInvalidate(old) }
        guard !sliceRanges.isEmpty else { return false }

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
        guard createStatus == kCMBlockBufferNoErr, let bb = blockBuffer else { return false }

        var dstRaw: UnsafeMutablePointer<Int8>?
        var dstLen = 0
        let ptrStatus = CMBlockBufferGetDataPointer(
            bb,
            atOffset: 0,
            lengthAtOffsetOut: &dstLen,
            totalLengthOut: nil,
            dataPointerOut: &dstRaw
        )
        guard ptrStatus == kCMBlockBufferNoErr, let dstBase = dstRaw, dstLen >= totalLen else { return false }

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
        guard sbStatus == noErr, let sb = sampleBuffer else { return false }

        var infoFlags = VTDecodeInfoFlags()
        let submitNs = DispatchTime.now().uptimeNanoseconds
        let decodeStatus = VTDecompressionSessionDecodeFrame(
            activeSession,
            sampleBuffer: sb,
            flags: [._EnableAsynchronousDecompression],
            infoFlagsOut: &infoFlags
        ) { [weak self] status, flags, imageBuffer, _, _ in
            let ms = Double(DispatchTime.now().uptimeNanoseconds &- submitNs) / 1_000_000.0
            if status != noErr {
                self?.lock.withLock {
                    self?._lastErrorStatus = status
                    self?._lastErrorStage = "async_decode"
                }
            }
            completion(status == noErr && !flags.contains(.frameDropped) ? imageBuffer : nil, ms)
        }
        if decodeStatus != noErr {
            lock.lock()
            _lastErrorStatus = decodeStatus
            _lastErrorStage = "sync_decode"
            if session === activeSession {
                session = nil
                formatDescription = nil
            }
            lock.unlock()
            VTDecompressionSessionInvalidate(activeSession)
            return false
        }
        return !infoFlags.contains(.frameDropped)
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
        let old = session
        session = nil
        formatDescription = nil
        activeConfigGen = nil
        activeVPS.removeAll(keepingCapacity: true)
        activeSPS.removeAll(keepingCapacity: true)
        activePPS.removeAll(keepingCapacity: true)
        lastConfigBytes = Data()
        lock.unlock()
        if let old { VTDecompressionSessionInvalidate(old) }
    }

    /// 先成功构建新 FormatDescription 与新 VTDecompressionSession，再原子替换旧会话（构建失败绝不摧毁正在工作的旧会话）。
    private func rebuildSessionLocked(
        codec: NNVideoCodec,
        paramSets: [Data],
        joinedConfig: Data
    ) -> VTDecompressionSession? {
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

        guard status == noErr, let fmt = fmtOut else {
            _lastErrorStatus = status
            _lastErrorStage = "format_desc"
            return nil
        }

        let destPixelFormat = Self.preferredOutputPixelFormat(for: codec)
        let destAttrs: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: destPixelFormat,
            kCVPixelBufferMetalCompatibilityKey: true,
            kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary
        ]
        let decoderSpec: [CFString: Any] = [
            kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder: kCFBooleanTrue!
        ]
        var created: VTDecompressionSession?
        let decStatus = VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            formatDescription: fmt,
            decoderSpecification: decoderSpec as CFDictionary,
            imageBufferAttributes: destAttrs as CFDictionary,
            outputCallback: nil,
            decompressionSessionOut: &created
        )
        guard decStatus == noErr, let s = created else {
            _lastErrorStatus = decStatus
            _lastErrorStage = "session_create"
            return nil
        }
        VTSessionSetProperty(s, key: kVTDecompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(s, key: kVTDecompressionPropertyKey_MaximizePowerEfficiency, value: kCFBooleanFalse)
        let old = session
        self.codec = codec
        self.formatDescription = fmt
        self.session = s
        self.lastConfigBytes = joinedConfig
        return old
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
