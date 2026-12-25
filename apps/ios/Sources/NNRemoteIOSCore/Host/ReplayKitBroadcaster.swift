import CoreMedia
import Foundation
import ReplayKit
import VideoToolbox

/// iOS 被控端屏幕共享辅助基类（供 Xcode Broadcast Upload Extension 继承使用）：
/// iOS 沙盒规定跨应用全屏共享须运行在 `RPBroadcastSampleHandler` 扩展进程中；
/// 本类将 ReplayKit `CMSampleBuffer` 直送 VideoToolbox 低延迟零 B 帧硬编，输出 Annex-B 载荷。
open class NNReplayKitSampleHandler: RPBroadcastSampleHandler {
    private var compressionSession: VTCompressionSession?
    private var encodedWidth: Int32 = 0
    private var encodedHeight: Int32 = 0
    public var onEncodedAnnexB: ((Data, Bool, UInt64, UInt16, UInt16) -> Void)?

    public override func broadcastFinished() {
        if let s = compressionSession {
            VTCompressionSessionInvalidate(s)
            compressionSession = nil
        }
    }

    public override func processSampleBuffer(
        _ sampleBuffer: CMSampleBuffer,
        with sampleBufferType: RPSampleBufferType
    ) {
        guard sampleBufferType == .video,
              let pb = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
        let w = Int32(CVPixelBufferGetWidth(pb))
        let h = Int32(CVPixelBufferGetHeight(pb))
        guard w > 0, h > 0 else { return }

        if compressionSession == nil || encodedWidth != w || encodedHeight != h {
            setupEncoder(width: w, height: h)
        }
        guard let session = compressionSession else { return }
        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        let ptsUs = UInt64(max(0, CMTimeGetSeconds(pts) * 1_000_000.0))

        VTCompressionSessionEncodeFrame(
            session,
            imageBuffer: pb,
            presentationTimeStamp: pts,
            duration: .invalid,
            frameProperties: nil,
            infoFlagsOut: nil
        ) { [weak self] status, _, encodedSample in
            guard status == noErr, let encodedSample, let self else { return }
            if let (annexB, isIdr) = Self.extractH264AnnexB(from: encodedSample) {
                self.onEncodedAnnexB?(annexB, isIdr, ptsUs, UInt16(w), UInt16(h))
            }
        }
    }

    private func setupEncoder(width: Int32, height: Int32) {
        if let old = compressionSession {
            VTCompressionSessionInvalidate(old)
            compressionSession = nil
        }
        var session: VTCompressionSession?
        guard VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: width,
            height: height,
            codecType: kCMVideoCodecType_H264,
            encoderSpecification: nil,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: nil,
            refcon: nil,
            compressionSessionOut: &session
        ) == noErr, let session else { return }

        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: 60 as CFNumber)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate, value: 6_000_000 as CFNumber)
        VTCompressionSessionPrepareToEncodeFrames(session)

        compressionSession = session
        encodedWidth = width
        encodedHeight = height
    }

    private static func extractH264AnnexB(from sample: CMSampleBuffer) -> (Data, Bool)? {
        guard let block = CMSampleBufferGetDataBuffer(sample) else { return nil }
        var totalLen = 0
        var dataPtr: UnsafeMutablePointer<Int8>?
        guard CMBlockBufferGetDataPointer(
            block, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: &totalLen, dataPointerOut: &dataPtr
        ) == noErr, let base = dataPtr else { return nil }

        let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[CFString: Any]]
        let notSync = (attachments?.first?[kCMSampleAttachmentKey_NotSync] as? Bool) ?? false
        let isIdr = !notSync

        let startCode: [UInt8] = [0, 0, 0, 1]
        var out = Data()
        if isIdr, let fmt = CMSampleBufferGetFormatDescription(sample) {
            for idx in 0..<2 {
                var pPtr: UnsafePointer<UInt8>?
                var pSize = 0
                if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                    fmt, parameterSetIndex: idx, parameterSetPointerOut: &pPtr,
                    parameterSetSizeOut: &pSize, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil
                ) == noErr, let pPtr, pSize > 0 {
                    out.append(contentsOf: startCode)
                    out.append(pPtr, count: pSize)
                }
            }
        }

        var offset = 0
        while offset + 4 <= totalLen {
            var beLen: UInt32 = 0
            memcpy(&beLen, base.advanced(by: offset), 4)
            let nalLen = Int(UInt32(bigEndian: beLen))
            offset += 4
            guard nalLen > 0, offset + nalLen <= totalLen else { break }
            out.append(contentsOf: startCode)
            out.append(UnsafeRawPointer(base.advanced(by: offset)).assumingMemoryBound(to: UInt8.self), count: nalLen)
            offset += nalLen
        }
        return (out, isIdr)
    }
}
