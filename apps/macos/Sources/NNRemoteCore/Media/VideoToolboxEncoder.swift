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

public struct NNHevcSpsInfo: Equatable, Sendable {
    public let profileIdc: UInt8
    public let tierFlag: UInt8
    public let levelIdc: UInt8
    public let chromaFormatIdc: UInt8
    public let bitDepthLuma: UInt8
    public let bitDepthChroma: UInt8
    public let codedWidth: UInt32
    public let codedHeight: UInt32
    public let vuiPresent: Bool
    public let videoFullRangeFlag: Bool?
    public let colourPrimaries: UInt8?
    public let transferCharacteristics: UInt8?
    public let matrixCoeffs: UInt8?

    public func matches(codec: NNVideoCodec, colorSpace: NNVideoColorSpace) -> Bool {
        let codecOk: Bool
        switch codec {
        case .h264_8Bit: return false
        case .hevc8BitMain:
            codecOk = (profileIdc == 1 || profileIdc == 2) && chromaFormatIdc == 1 && bitDepthLuma == 8
        case .hevc10BitMain10:
            codecOk = profileIdc == 2 && chromaFormatIdc == 1 && bitDepthLuma == 10 && bitDepthChroma == 10
        case .hevc8Bit444:
            codecOk = profileIdc == 4 && chromaFormatIdc == 3 && bitDepthLuma == 8 && bitDepthChroma == 8
        case .hevc10Bit444:
            codecOk = profileIdc == 4 && chromaFormatIdc == 3 && bitDepthLuma == 10 && bitDepthChroma == 10
        }
        guard codecOk else { return false }
        if colorSpace == .hdr10PqBt2020 {
            return vuiPresent
                && colourPrimaries == 9
                && transferCharacteristics == 16
                && matrixCoeffs == 9
                && videoFullRangeFlag != true
        }
        return true
    }
}

/// 硬件视频编码器（macOS VideoToolbox）：
/// - 必选支持 `H.264 8-bit`，按协商支持 `HEVC 8-bit Main`、`HEVC Main10 HDR10` 与 `HEVC 4:4:4 (8/10-bit)`；
/// - 强制关闭 B 帧（`AllowFrameReordering = false`）并启用低延迟实时模式；
/// - 显式检查关键 `VTSessionSetProperty` 返回码并在 HDR10 模式下显式配置 BT.2020 + ST.2084 PQ VUI（`RD-020`）；
/// - IDR 帧自动前置 Annex-B 参数集（H.264 SPS/PPS 或 HEVC VPS/SPS/PPS）；
/// - 发生 `kVTInvalidSessionErr`（如睡眠唤醒）时自动重建会话并强制补发新 IDR。
public final class VideoToolboxEncoder {
    private var session: VTCompressionSession?
    private let codec: NNVideoCodec
    private let colorSpace: NNVideoColorSpace
    private let requireHardware: Bool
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
        colorSpace: NNVideoColorSpace = .sdrBt709,
        requireHardware: Bool = false,
        onEncoded: @escaping (EncodedFramePacket) -> Void
    ) throws {
        self.codec = codec
        self.colorSpace = colorSpace
        self.requireHardware = requireHardware
        self.visibleWidth = UInt16(max(2, min(visibleWidth, Int(UInt16.max))))
        self.visibleHeight = UInt16(max(2, min(visibleHeight, Int(UInt16.max))))
        self.codedWidth = Self.align16(visibleWidth)
        self.codedHeight = Self.align16(visibleHeight)
        self.bitrateBps = max(500_000, min(bitrateBps, 500_000_000))
        self.fps = max(15, min(fps, 240))
        self.onEncoded = onEncoded
        try createSession()
    }

    deinit {
        invalidate()
    }

    public var isUsingHardwareEncoder: Bool {
        lock.lock()
        let active = session
        lock.unlock()
        guard let s = active else { return false }
        var hwVal: CFTypeRef?
        let st = withUnsafeMutablePointer(to: &hwVal) { ptr in
            VTSessionCopyProperty(
                s,
                key: kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,
                allocator: kCFAllocatorDefault,
                valueOut: UnsafeMutableRawPointer(ptr)
            )
        }
        guard st == noErr, let cf = hwVal, CFGetTypeID(cf) == CFBooleanGetTypeID() else { return false }
        return CFBooleanGetValue(unsafeBitCast(cf, to: CFBoolean.self))
    }

    /// 探测本机硬件是否支持指定编码器真实创建。
    public static func probeHardwareSupport(codec: NNVideoCodec) -> Bool {
        probeHardwareEncode(codec: codec, colorSpace: .sdrBt709)
    }

    private static let encodeProbeLock = NSLock()
    private static var encodeProbeCache: [String: Bool] = [:]

    /// 严格硬件编码闭环探测（§6.4.1 & RD-020）：
    /// 1. 强制 RequireHardwareAcceleratedVideoEncoder + 核实 UsingHardwareAcceleratedVideoEncoder == true；
    /// 2. 实际编码 1 帧合成色块（HDR 档位使用含饱和原色与黑白阶梯的真 BT.2020 PQ 视频范围像素缓冲）；
    /// 3. 解析输出 HEVC SPS 核实 profile_idc / chroma_format_idc / bit_depth 及 VUI（9/16/9 + video_full_range_flag == false）；
    /// 4. HDR10 档位再经 VideoToolboxDecoder 闭环解出像素，核实饱和原色与黑/白阶梯零范围截断与零 P3->BT.2020 偏色。
    public static func probeHardwareEncode(
        codec: NNVideoCodec,
        colorSpace: NNVideoColorSpace
    ) -> Bool {
        let key = "\(codec.rawValue)_\(colorSpace.rawValue)"
        encodeProbeLock.lock()
        if let cached = encodeProbeCache[key] {
            encodeProbeLock.unlock()
            return cached
        }
        encodeProbeLock.unlock()

        let ok = runHardwareEncodeProbe(codec: codec, colorSpace: colorSpace)
        encodeProbeLock.lock()
        encodeProbeCache[key] = ok
        encodeProbeLock.unlock()
        return ok
    }

    private static func runHardwareEncodeProbe(
        codec: NNVideoCodec,
        colorSpace: NNVideoColorSpace
    ) -> Bool {
        let w = 320
        let h = 192
        let pixFmt = VideoToolboxDecoder.preferredOutputPixelFormat(for: codec)
        guard let pb = makeColorPatchPixelBuffer(width: w, height: h, pixelFormat: pixFmt, isHdrPq: colorSpace == .hdr10PqBt2020) else {
            return false
        }

        var encodedIdr: Data?
        let sem = DispatchSemaphore(value: 0)
        guard let enc = try? VideoToolboxEncoder(
            codec: codec,
            visibleWidth: w,
            visibleHeight: h,
            bitrateBps: 12_000_000,
            fps: 60,
            colorSpace: colorSpace,
            requireHardware: true,
            onEncoded: { pkt in
                if pkt.kind == .idrWithConfig && encodedIdr == nil {
                    encodedIdr = pkt.annexBData
                    sem.signal()
                }
            }
        ) else {
            return false
        }
        defer { enc.invalidate() }
        guard enc.isUsingHardwareEncoder else { return false }

        enc.requestKeyFrame()
        enc.encode(pixelBuffer: pb, ptsUs: 1000)
        enc.flush()
        _ = sem.wait(timeout: .now() + .seconds(2))

        guard let idr = encodedIdr, !idr.isEmpty else { return false }
        if !codec.isHevc { return true }

        guard let sps = parseHevcSps(annexB: idr),
              sps.matches(codec: codec, colorSpace: colorSpace) else {
            return false
        }

        // RD-020: HDR10 档位执行已知饱和原色色块 + 中性黑白阶梯的编解码闭环像素校验
        if colorSpace == .hdr10PqBt2020 {
            var decodedPb: CVPixelBuffer?
            let decSem = DispatchSemaphore(value: 0)
            let dec = VideoToolboxDecoder(onDecodedFrame: { outPb, _ in
                if decodedPb == nil {
                    decodedPb = outPb
                    decSem.signal()
                }
            })
            defer { dec.invalidate() }
            dec.decode(annexB: idr, codec: codec, ptsUs: 1000, configGen: 1)
            dec.waitForAsynchronousFrames()
            _ = decSem.wait(timeout: .now() + .seconds(2))
            guard let outPb = decodedPb else { return false }
            return verifyDecodedHdrPatch(outPb)
        }
        return true
    }

    /// 构造四象限测试色块：左上黑 (Y=64,Cb=512,Cr=512)、右上 1000-nit 白 (Y=723,Cb=512,Cr=512)、
    /// 左下饱和 BT.2020 红 (Y=294,Cb=387,Cr=960)、右下饱和 BT.2020 蓝 (Y=116,Cb=960,Cr=476)。
    private static func makeColorPatchPixelBuffer(
        width: Int,
        height: Int,
        pixelFormat: OSType,
        isHdrPq: Bool
    ) -> CVPixelBuffer? {
        var pbOpt: CVPixelBuffer?
        let attrs: [CFString: Any] = [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary]
        guard CVPixelBufferCreate(kCFAllocatorDefault, width, height, pixelFormat, attrs as CFDictionary, &pbOpt) == kCVReturnSuccess,
              let pb = pbOpt else { return nil }

        if isHdrPq {
            CVBufferSetAttachment(pb, kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_2020, .shouldPropagate)
            CVBufferSetAttachment(pb, kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ, .shouldPropagate)
            CVBufferSetAttachment(pb, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_2020, .shouldPropagate)
        } else {
            CVBufferSetAttachment(pb, kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2, .shouldPropagate)
            CVBufferSetAttachment(pb, kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_709_2, .shouldPropagate)
            CVBufferSetAttachment(pb, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2, .shouldPropagate)
        }

        CVPixelBufferLockBaseAddress(pb, [])
        defer { CVPixelBufferUnlockBaseAddress(pb, []) }
        let is10Bit = (pixelFormat == kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
            || pixelFormat == kCVPixelFormatType_444YpCbCr10BiPlanarVideoRange)
        let yH = CVPixelBufferGetHeightOfPlane(pb, 0)
        let yW = CVPixelBufferGetWidthOfPlane(pb, 0)
        let yBpr = CVPixelBufferGetBytesPerRowOfPlane(pb, 0)
        let uvH = CVPixelBufferGetHeightOfPlane(pb, 1)
        let uvW = CVPixelBufferGetWidthOfPlane(pb, 1)
        let uvBpr = CVPixelBufferGetBytesPerRowOfPlane(pb, 1)

        guard let yBase = CVPixelBufferGetBaseAddressOfPlane(pb, 0),
              let uvBase = CVPixelBufferGetBaseAddressOfPlane(pb, 1) else { return nil }

        if is10Bit {
            // x420 / x444: 10-bit code stored in MSBs (code10 << 6)
            for y in 0..<yH {
                let row = yBase.advanced(by: y * yBpr).assumingMemoryBound(to: UInt16.self)
                let bot = y >= yH / 2
                for x in 0..<yW {
                    let right = x >= yW / 2
                    let y10: UInt16 = switch (right, bot) {
                    case (false, false): 64
                    case (true, false): 723
                    case (false, true): 294
                    case (true, true): 116
                    }
                    row[x] = y10 << 6
                }
            }
            for y in 0..<uvH {
                let row = uvBase.advanced(by: y * uvBpr).assumingMemoryBound(to: UInt16.self)
                let bot = y >= uvH / 2
                for x in 0..<uvW {
                    let right = x >= uvW / 2
                    let (cb10, cr10): (UInt16, UInt16) = switch (right, bot) {
                    case (false, false): (512, 512)
                    case (true, false): (512, 512)
                    case (false, true): (387, 960)
                    case (true, true): (960, 476)
                    }
                    row[x * 2] = cb10 << 6
                    row[x * 2 + 1] = cr10 << 6
                }
            }
        } else {
            for y in 0..<yH {
                let row = yBase.advanced(by: y * yBpr).assumingMemoryBound(to: UInt8.self)
                for x in 0..<yW {
                    row[x] = (x >= yW / 2) ? 210 : 32
                }
            }
            for y in 0..<uvH {
                let row = uvBase.advanced(by: y * uvBpr).assumingMemoryBound(to: UInt8.self)
                for x in 0..<uvW {
                    row[x * 2] = 128
                    row[x * 2 + 1] = 128
                }
            }
        }
        return pb
    }

    private static func verifyDecodedHdrPatch(_ pb: CVPixelBuffer) -> Bool {
        let fmt = CVPixelBufferGetPixelFormatType(pb)
        guard fmt == kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
            || fmt == kCVPixelFormatType_444YpCbCr10BiPlanarVideoRange else {
            return false
        }
        CVPixelBufferLockBaseAddress(pb, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(pb, .readOnly) }
        guard let yBase = CVPixelBufferGetBaseAddressOfPlane(pb, 0),
              let uvBase = CVPixelBufferGetBaseAddressOfPlane(pb, 1) else { return false }
        let yW = CVPixelBufferGetWidthOfPlane(pb, 0)
        let yH = CVPixelBufferGetHeightOfPlane(pb, 0)
        let yBpr = CVPixelBufferGetBytesPerRowOfPlane(pb, 0)
        let uvW = CVPixelBufferGetWidthOfPlane(pb, 1)
        let uvH = CVPixelBufferGetHeightOfPlane(pb, 1)
        let uvBpr = CVPixelBufferGetBytesPerRowOfPlane(pb, 1)

        func readY(_ x: Int, _ y: Int) -> Int {
            let row = yBase.advanced(by: y * yBpr).assumingMemoryBound(to: UInt16.self)
            return Int(row[x] >> 6)
        }
        func readUV(_ x: Int, _ y: Int) -> (Int, Int) {
            let row = uvBase.advanced(by: y * uvBpr).assumingMemoryBound(to: UInt16.self)
            return (Int(row[x * 2] >> 6), Int(row[x * 2 + 1] >> 6))
        }

        // 采样四象限中心点，防止编码边界振铃，校验黑/白/红/蓝无范围截断且色度无 P3 偏移
        let yBlack = readY(yW / 4, yH / 4)
        let yWhite = readY(3 * yW / 4, yH / 4)
        let (cbBlack, crBlack) = readUV(uvW / 4, uvH / 4)
        let (cbRed, crRed) = readUV(uvW / 4, 3 * uvH / 4)
        let (cbBlue, crBlue) = readUV(3 * uvW / 4, 3 * uvH / 4)

        return abs(yBlack - 64) <= 16
            && abs(yWhite - 723) <= 24
            && abs(cbBlack - 512) <= 12
            && abs(crBlack - 512) <= 12
            && crRed >= 900 && cbRed <= 440
            && cbBlue >= 900 && crBlue <= 520
    }

    /// 解析 Annex-B 码流中的首个 HEVC SPS（用于 Mac 侧编码探针与 RD-020 VUI 核验）。
    public static func parseHevcSps(annexB: Data) -> NNHevcSpsInfo? {
        for nal in VideoToolboxDecoder.splitAnnexBNalus(annexB) {
            guard nal.count >= 4, ((nal[0] >> 1) & 0x3F) == 33 else { continue }
            if let parsed = parseHevcSpsNalu(nal) { return parsed }
        }
        return nil
    }

    private static func parseHevcSpsNalu(_ nal: Data) -> NNHevcSpsInfo? {
        // Strip emulation prevention bytes (00 00 03 -> 00 00) from payload after 2-byte NAL header
        var rbsp: [UInt8] = []
        rbsp.reserveCapacity(nal.count)
        var zeros = 0
        for i in 2..<nal.count {
            let b = nal[i]
            if zeros >= 2 && b == 0x03 {
                zeros = 0
                continue
            }
            rbsp.append(b)
            zeros = (b == 0) ? (zeros + 1) : 0
        }

        var bitPos = 0
        func readBit() -> UInt32? {
            let idx = bitPos >> 3
            guard idx < rbsp.count else { return nil }
            let shift = 7 - (bitPos & 7)
            bitPos += 1
            return UInt32((rbsp[idx] >> shift) & 1)
        }
        func readBits(_ n: Int) -> UInt32? {
            guard n <= 32 else { return nil }
            var v: UInt32 = 0
            for _ in 0..<n {
                guard let b = readBit() else { return nil }
                v = (v << 1) | b
            }
            return v
        }
        func skipBits(_ n: Int) -> Bool {
            guard bitPos + n <= rbsp.count * 8 else { return false }
            bitPos += n
            return true
        }
        func readUE() -> UInt32? {
            var z = 0
            while true {
                guard let b = readBit() else { return nil }
                if b == 1 { break }
                z += 1
                if z > 31 { return nil }
            }
            if z == 0 { return 0 }
            guard let suf = readBits(z) else { return nil }
            return ((1 << z) - 1) + suf
        }
        func readSE() -> Int32? {
            guard let c = readUE() else { return nil }
            let mag = Int32((c + 1) / 2)
            return (c % 2 == 1) ? mag : -mag
        }

        guard readBits(4) != nil,
              let maxSub = readBits(3),
              readBit() != nil,
              readBits(2) != nil,
              let tier = readBit(),
              let prof = readBits(5),
              skipBits(32),
              skipBits(48),
              let level = readBits(8) else { return nil }

        let subCnt = Int(maxSub)
        var subProf = Array(repeating: false, count: min(subCnt, 7))
        var subLvl = Array(repeating: false, count: min(subCnt, 7))
        for i in 0..<subProf.count {
            guard let sp = readBit(), let sl = readBit() else { return nil }
            subProf[i] = sp != 0
            subLvl[i] = sl != 0
        }
        if subCnt > 0 {
            guard skipBits((8 - subCnt) * 2) else { return nil }
        }
        for i in 0..<subProf.count {
            if subProf[i] { guard skipBits(88) else { return nil } }
            if subLvl[i] { guard skipBits(8) else { return nil } }
        }

        guard readUE() != nil,
              let chroma = readUE() else { return nil }
        if chroma == 3 { guard readBit() != nil else { return nil } }
        guard let w = readUE(), let h = readUE(), let conf = readBit() else { return nil }
        if conf != 0 {
            for _ in 0..<4 { guard readUE() != nil else { return nil } }
        }
        guard let bdLumaM8 = readUE(), let bdChromaM8 = readUE(), let pocM4 = readUE(),
              let subOrd = readBit() else { return nil }
        let startLayer = (subOrd != 0) ? 0 : subCnt
        for _ in startLayer...subCnt {
            guard readUE() != nil, readUE() != nil, readUE() != nil else { return nil }
        }
        for _ in 0..<6 { guard readUE() != nil else { return nil } }
        guard let scaleEn = readBit() else { return nil }
        if scaleEn != 0 {
            guard let scalePres = readBit() else { return nil }
            if scalePres != 0 {
                for sizeId in 0..<4 {
                    let step = (sizeId == 3) ? 3 : 1
                    var mid = 0
                    while mid < 6 {
                        guard let pred = readBit() else { return nil }
                        if pred == 0 {
                            guard readUE() != nil else { return nil }
                        } else {
                            let coefNum = min(64, 1 << (4 + (sizeId << 1)))
                            if sizeId > 1 { guard readSE() != nil else { return nil } }
                            for _ in 0..<coefNum { guard readSE() != nil else { return nil } }
                        }
                        mid += step
                    }
                }
            }
        }
        guard readBit() != nil, readBit() != nil, let pcmEn = readBit() else { return nil }
        if pcmEn != 0 {
            guard skipBits(8), readUE() != nil, readUE() != nil, readBit() != nil else { return nil }
        }
        guard let numSt = readUE(), numSt <= 64 else { return nil }
        var numDelta: [Int] = []
        for idx in 0..<Int(numSt) {
            let inter: Bool = (idx != 0) ? ((readBit() ?? 0) != 0) : false
            if inter {
                guard readBit() != nil, readUE() != nil else { return nil }
                let refCnt = numDelta[idx - 1]
                var cnt = 0
                for _ in 0...refCnt {
                    guard let used = readBit() else { return nil }
                    let useDelta = (used == 0) ? ((readBit() ?? 0) != 0) : true
                    if used != 0 || useDelta { cnt += 1 }
                }
                numDelta.append(cnt)
            } else {
                guard let neg = readUE(), let pos = readUE() else { return nil }
                for _ in 0..<Int(neg) { guard readUE() != nil, readBit() != nil else { return nil } }
                for _ in 0..<Int(pos) { guard readUE() != nil, readBit() != nil else { return nil } }
                numDelta.append(Int(neg + pos))
            }
        }
        guard let ltPres = readBit() else { return nil }
        if ltPres != 0 {
            guard let numLt = readUE() else { return nil }
            for _ in 0..<Int(numLt) {
                guard skipBits(Int(pocM4) + 4), readBit() != nil else { return nil }
            }
        }
        guard readBit() != nil, readBit() != nil, let vuiBit = readBit() else { return nil }
        let vuiPresent = vuiBit != 0
        var fullRange: Bool? = nil
        var primaries: UInt8? = nil
        var transfer: UInt8? = nil
        var matrix: UInt8? = nil
        if vuiPresent {
            if readBit() == 1 {
                guard let ar = readBits(8) else { return nil }
                if ar == 255 { guard skipBits(32) else { return nil } }
            }
            if readBit() == 1 { guard readBit() != nil else { return nil } }
            if readBit() == 1 {
                guard readBits(3) != nil, let fr = readBit(), let cd = readBit() else { return nil }
                fullRange = (fr != 0)
                if cd != 0 {
                    guard let p = readBits(8), let t = readBits(8), let m = readBits(8) else { return nil }
                    primaries = UInt8(p)
                    transfer = UInt8(t)
                    matrix = UInt8(m)
                }
            }
        }
        return NNHevcSpsInfo(
            profileIdc: UInt8(prof),
            tierFlag: UInt8(tier),
            levelIdc: UInt8(level),
            chromaFormatIdc: UInt8(chroma),
            bitDepthLuma: UInt8(bdLumaM8 + 8),
            bitDepthChroma: UInt8(bdChromaM8 + 8),
            codedWidth: w,
            codedHeight: h,
            vuiPresent: vuiPresent,
            videoFullRangeFlag: fullRange,
            colourPrimaries: primaries,
            transferCharacteristics: transfer,
            matrixCoeffs: matrix
        )
    }

    public func requestKeyFrame() {
        lock.lock()
        forceNextKeyFrame = true
        lock.unlock()
    }

    public func updateBitrate(_ newBitrateBps: Int) {
        lock.lock()
        bitrateBps = max(500_000, min(newBitrateBps, 500_000_000))
        if let s = session {
            let stMean = VTSessionSetProperty(s, key: kVTCompressionPropertyKey_AverageBitRate, value: bitrateBps as CFNumber)
            // 同时收紧瞬时突发码率上限（1.25×/1s），防止弱网降码率后关键帧瞬间撑爆队列
            let peakBytesPerSec = Int(Double(bitrateBps) * 1.25 / 8.0)
            let limits: [NSNumber] = [NSNumber(value: peakBytesPerSec), NSNumber(value: 1)]
            let stLim = VTSessionSetProperty(s, key: kVTCompressionPropertyKey_DataRateLimits, value: limits as CFArray)
            if stMean != noErr || stLim != noErr {
                NSLog("[NNRemote] VideoToolboxEncoder updateBitrate failed mean=%d lim=%d", stMean, stLim)
            }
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

        var encoderSpec: [CFString: Any] = [
            kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: true
        ]
        if requireHardware {
            encoderSpec[kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder] = true
        }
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

        let setChecked: (CFString, CFTypeRef, Bool) throws -> Void = { key, val, required in
            let st = VTSessionSetProperty(s, key: key, value: val)
            if st != noErr && required {
                VTCompressionSessionInvalidate(s)
                throw NSError(domain: "NNRemote.VideoToolboxEncoder", code: Int(st), userInfo: [
                    NSLocalizedDescriptionKey: "VTSessionSetProperty(\(key)) failed: \(st)"
                ])
            }
        }

        try setChecked(kVTCompressionPropertyKey_RealTime, kCFBooleanTrue, false)
        try setChecked(kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse, true)
        try setChecked(kVTCompressionPropertyKey_AllowOpenGOP, kCFBooleanFalse, false)
        try setChecked(kVTCompressionPropertyKey_MaxFrameDelayCount, 0 as CFNumber, false)
        try setChecked(kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality, kCFBooleanTrue, false)
        try setChecked(kVTCompressionPropertyKey_ExpectedFrameRate, fps as CFNumber, false)
        try setChecked(kVTCompressionPropertyKey_AverageBitRate, bitrateBps as CFNumber, false)
        try setChecked(kVTCompressionPropertyKey_MaxKeyFrameInterval, (fps * 10) as CFNumber, false)

        if codec == .h264_8Bit {
            try setChecked(kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_High_AutoLevel, true)
        } else if codec == .hevc8BitMain {
            try setChecked(kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_HEVC_Main_AutoLevel, true)
        } else if codec == .hevc10BitMain10 {
            try setChecked(kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_HEVC_Main10_AutoLevel, true)
        } else if codec == .hevc8Bit444 {
            // macOS SDK 未导出公开 C 符号，使用运行时 CFString 并严格校验返回码（§6.4）
            try setChecked(kVTCompressionPropertyKey_ProfileLevel, "HEVC_Main444_AutoLevel" as CFString, true)
        } else if codec == .hevc10Bit444 {
            try setChecked(kVTCompressionPropertyKey_ProfileLevel, "HEVC_Main44410_AutoLevel" as CFString, true)
        }

        // RD-020: 显式配置并严格校验 BT.2020 + ST.2084 PQ VUI 属性（绝不静默丢弃失败）
        if colorSpace == .hdr10PqBt2020 {
            try setChecked(kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_2020, true)
            try setChecked(kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ, true)
            try setChecked(kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_2020, true)
        } else {
            try setChecked(kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2, false)
            try setChecked(kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2, false)
            try setChecked(kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2, false)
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
