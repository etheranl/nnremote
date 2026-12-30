import AppKit
import CoreVideo
import Metal
import MetalKit
import CNNCore

/// 画面适配方式（对标 Parsec / UU 远程：等比完整适应 / 铺满裁切 / 1:1 原始像素）。
public enum NNViewScaleMode: Int, CaseIterable, Identifiable, Sendable {
    case fit = 0
    case fill = 1
    case original = 2

    public var id: Int { rawValue }
}

private struct NNQuadVertex {
    var position: SIMD2<Float>
    var texCoord: SIMD2<Float>
}

private struct NNColorUniforms {
    var is10Bit: UInt32
    var isHdrPq: UInt32
    var useNearest: UInt32
    var edrHeadroom: Float
    var sdrWhiteNits: Float
    var pad0: Float = 0
    var pad1: Float = 0
    var pad2: Float = 0
}

fileprivate func computeViewRects(dstSize: CGSize, srcSize: CGSize, viewScaleMode: NNViewScaleMode) -> (src: CGRect, dst: CGRect) {
    let dw = max(1.0, dstSize.width)
    let dh = max(1.0, dstSize.height)
    let sw = max(1.0, srcSize.width)
    let sh = max(1.0, srcSize.height)
    switch viewScaleMode {
    case .fit:
        let dstAr = dw / dh
        let srcAr = sw / sh
        let outW = srcAr > dstAr ? dw : dh * srcAr
        let outH = srcAr > dstAr ? dw / srcAr : dh
        return (
            CGRect(x: 0, y: 0, width: sw, height: sh),
            CGRect(x: (dw - outW) * 0.5, y: (dh - outH) * 0.5, width: outW, height: outH)
        )
    case .fill:
        let dstAr = dw / dh
        let srcAr = sw / sh
        let cropW = srcAr > dstAr ? sh * dstAr : sw
        let cropH = srcAr > dstAr ? sh : sw / dstAr
        return (
            CGRect(x: (sw - cropW) * 0.5, y: (sh - cropH) * 0.5, width: cropW, height: cropH),
            CGRect(x: 0, y: 0, width: dw, height: dh)
        )
    case .original:
        let sx = sw <= dw ? 0 : (sw - dw) * 0.5
        let scw = min(sw, dw)
        let dx = sw <= dw ? (dw - sw) * 0.5 : 0
        let dcw = scw
        let sy = sh <= dh ? 0 : (sh - dh) * 0.5
        let sch = min(sh, dh)
        let dy = sh <= dh ? (dh - sh) * 0.5 : 0
        let dch = sch
        return (
            CGRect(x: sx, y: sy, width: scw, height: sch),
            CGRect(x: dx, y: dy, width: dcw, height: dch)
        )
    }
}

/// AppKit 只更新几何和可见状态。只在串行渲染队列调用 nextDrawable 和提交 GPU 命令。
public final class MetalVideoRenderer: @unchecked Sendable {
    private let metalLayer: CAMetalLayer
    private let commandQueue: MTLCommandQueue?
    private let sdrPipelineState: MTLRenderPipelineState?
    private let hdrToSdrPipelineState: MTLRenderPipelineState?
    private let edrPipelineState: MTLRenderPipelineState?
    private var textureCache: CVMetalTextureCache?
    private let worker = DispatchQueue(label: "dev.nnremote.metal", qos: .userInteractive)
    private let lock = NSLock()
    private var scheduled = false
    private var dirty = false
    private var drawableRetries = 0
    private var visible = false
    private var mode: NNViewScaleMode = .fit
    private var edrHeadroom: Float = 1.0
    private var sdrWhiteNits: Float = 203.0
    private var streamIsHdr: Bool = false
    private var current: VideoTimeline?
    private var latest: (CVPixelBuffer, NNVideoFrameID)?
    private var size: CGSize = .zero

    private static let shaderSource = """
    #include <metal_stdlib>
    using namespace metal;

    struct VertexIn {
        float2 position;
        float2 texCoord;
    };

    struct VertexOut {
        float4 position [[position]];
        float2 texCoord;
    };

    struct ColorUniforms {
        uint is10Bit;
        uint isHdrPq;
        uint useNearest;
        float edrHeadroom;
        float sdrWhiteNits;
        float _pad0;
        float _pad1;
        float _pad2;
    };

    vertex VertexOut nn_vertex(uint vid [[vertex_id]], constant VertexIn *verts [[buffer(0)]]) {
        VertexOut out;
        out.position = float4(verts[vid].position, 0.0, 1.0);
        out.texCoord = verts[vid].texCoord;
        return out;
    }

    static float3 decode_ycbcr(
        float2 tc,
        texture2d<float> texY,
        texture2d<float> texUV,
        constant ColorUniforms &u
    ) {
        constexpr sampler sLin(mag_filter::linear, min_filter::linear, address::clamp_to_edge);
        constexpr sampler sNear(mag_filter::nearest, min_filter::nearest, address::clamp_to_edge);
        float yRaw = (u.useNearest != 0u) ? texY.sample(sNear, tc).r : texY.sample(sLin, tc).r;
        float2 uvRaw = (u.useNearest != 0u) ? texUV.sample(sNear, tc).rg : texUV.sample(sLin, tc).rg;

        float yNorm, cb, cr;
        if (u.is10Bit != 0u) {
            // x420 / x444: 10-bit code stored in MSBs of 16-bit channel (low 6 bits are 0).
            float codeY = yRaw * (65535.0 / 64.0);
            float2 codeUV = uvRaw * (65535.0 / 64.0);
            yNorm = (codeY - 64.0) / 876.0;
            cb = (codeUV.x - 512.0) / 896.0;
            cr = (codeUV.y - 512.0) / 896.0;
        } else {
            yNorm = (yRaw - (16.0 / 255.0)) * (255.0 / 219.0);
            cb = (uvRaw.x - 0.5) * (255.0 / 224.0);
            cr = (uvRaw.y - 0.5) * (255.0 / 224.0);
        }

        if (u.isHdrPq != 0u) {
            // ITU-R BT.2020 NCL
            float r = yNorm + 1.4746 * cr;
            float g = yNorm - 0.164553 * cb - 0.571353 * cr;
            float b = yNorm + 1.8814 * cb;
            return float3(r, g, b);
        } else {
            // ITU-R BT.709
            float r = yNorm + 1.5748 * cr;
            float g = yNorm - 0.187324 * cb - 0.468124 * cr;
            float b = yNorm + 1.8556 * cb;
            return float3(r, g, b);
        }
    }

    static float3 pq_to_linear_nits(float3 pq) {
        pq = saturate(pq);
        const float invM1 = 16384.0 / 2610.0;
        const float invM2 = 32.0 / 2523.0;
        const float c1 = 3424.0 / 4096.0;
        const float c2 = 2413.0 / 128.0;
        const float c3 = 2392.0 / 128.0;
        float3 p = pow(pq, invM2);
        float3 num = max(p - c1, 0.0);
        float3 den = max(c2 - c3 * p, 1e-6);
        return pow(num / den, invM1) * 10000.0;
    }

    static float3 srgb_to_linear(float3 c) {
        c = saturate(c);
        float3 lo = c / 12.92;
        float3 hi = pow((c + 0.055) / 1.055, 2.4);
        return select(hi, lo, c <= 0.04045);
    }

    static float3 linear_to_srgb(float3 c) {
        c = saturate(c);
        float3 lo = c * 12.92;
        float3 hi = 1.055 * pow(max(c, 1e-6), 1.0 / 2.4) - 0.055;
        return select(hi, lo, c <= 0.0031308);
    }

    static float3 bt709_to_bt2020_lin(float3 c) {
        return float3(
            dot(c, float3(0.6274039, 0.3292830, 0.0433131)),
            dot(c, float3(0.0690973, 0.9195404, 0.0113623)),
            dot(c, float3(0.0163914, 0.0880133, 0.8955953))
        );
    }

    static float3 bt2020_to_bt709_lin(float3 c) {
        return float3(
            dot(c, float3( 1.6604910, -0.5876411, -0.0728499)),
            dot(c, float3(-0.1245505,  1.1328999, -0.0083494)),
            dot(c, float3(-0.0181508, -0.1005789,  1.1187297))
        );
    }

    static float3 soft_knee_rolloff(float3 v, float headroom) {
        float H = max(1.0, headroom);
        float knee = 0.85 * H;
        float span = max(0.001, H - knee);
        float3 excess = max(v - knee, 0.0);
        float3 rolled = knee + span * (excess / (excess + span));
        return select(rolled, v, v <= knee);
    }

    // Pipeline 1: SDR display (.bgra8Unorm), SDR BT.709 stream
    fragment float4 nn_sdr_bt709_fragment(
        VertexOut in [[stage_in]],
        texture2d<float> texY [[texture(0)]],
        texture2d<float> texUV [[texture(1)]],
        constant ColorUniforms &u [[buffer(0)]]
    ) {
        float3 rgb = decode_ycbcr(in.texCoord, texY, texUV, u);
        return float4(saturate(rgb), 1.0);
    }

    // Pipeline 2: SDR display (.bgra8Unorm), HDR10 PQ BT.2020 stream -> Filmic/soft-knee tone map -> BT.709 sRGB
    fragment float4 nn_hdr_pq_to_sdr_tonemap_fragment(
        VertexOut in [[stage_in]],
        texture2d<float> texY [[texture(0)]],
        texture2d<float> texUV [[texture(1)]],
        constant ColorUniforms &u [[buffer(0)]]
    ) {
        float3 pqRgb = decode_ycbcr(in.texCoord, texY, texUV, u);
        float white = clamp(u.sdrWhiteNits, 80.0, 1000.0);
        float3 lin2020 = pq_to_linear_nits(pqRgb) / white;
        float3 lin709 = max(bt2020_to_bt709_lin(lin2020), 0.0);
        float3 mapped = soft_knee_rolloff(lin709, 1.0);
        return float4(linear_to_srgb(mapped), 1.0);
    }

    // Pipeline 3: EDR-capable display (.rgba16Float, extendedLinearITUR_2020), handles both HDR10 PQ & SDR BT.709 cleanly
    fragment float4 nn_hdr_pq_to_edr_fragment(
        VertexOut in [[stage_in]],
        texture2d<float> texY [[texture(0)]],
        texture2d<float> texUV [[texture(1)]],
        constant ColorUniforms &u [[buffer(0)]]
    ) {
        float3 rgb = decode_ycbcr(in.texCoord, texY, texUV, u);
        if (u.isHdrPq != 0u) {
            float white = clamp(u.sdrWhiteNits, 80.0, 1000.0);
            float3 lin2020 = pq_to_linear_nits(rgb) / white;
            float3 mapped = soft_knee_rolloff(max(lin2020, 0.0), u.edrHeadroom);
            return float4(mapped, 1.0);
        } else {
            float3 lin709 = srgb_to_linear(rgb);
            float3 lin2020 = max(bt709_to_bt2020_lin(lin709), 0.0);
            return float4(lin2020, 1.0);
        }
    }
    """

    fileprivate init(layer: CAMetalLayer) {
        metalLayer = layer
        let gpu = MTLCreateSystemDefaultDevice()
        layer.device = gpu
        layer.pixelFormat = .bgra8Unorm
        layer.framebufferOnly = true
        layer.maximumDrawableCount = 3
        layer.displaySyncEnabled = true
        layer.allowsNextDrawableTimeout = true
        layer.backgroundColor = NSColor.black.cgColor
        commandQueue = gpu?.makeCommandQueue()
        var sdrPipe: MTLRenderPipelineState?
        var tmPipe: MTLRenderPipelineState?
        var edrPipe: MTLRenderPipelineState?
        if let gpu {
            CVMetalTextureCacheCreate(kCFAllocatorDefault, nil, gpu, nil, &textureCache)
            do {
                let lib = try gpu.makeLibrary(source: Self.shaderSource, options: nil)
                let vFn = lib.makeFunction(name: "nn_vertex")

                let sdrDesc = MTLRenderPipelineDescriptor()
                sdrDesc.vertexFunction = vFn
                sdrDesc.fragmentFunction = lib.makeFunction(name: "nn_sdr_bt709_fragment")
                sdrDesc.colorAttachments[0].pixelFormat = .bgra8Unorm
                sdrPipe = try gpu.makeRenderPipelineState(descriptor: sdrDesc)

                let tmDesc = MTLRenderPipelineDescriptor()
                tmDesc.vertexFunction = vFn
                tmDesc.fragmentFunction = lib.makeFunction(name: "nn_hdr_pq_to_sdr_tonemap_fragment")
                tmDesc.colorAttachments[0].pixelFormat = .bgra8Unorm
                tmPipe = try gpu.makeRenderPipelineState(descriptor: tmDesc)

                let edrDesc = MTLRenderPipelineDescriptor()
                edrDesc.vertexFunction = vFn
                edrDesc.fragmentFunction = lib.makeFunction(name: "nn_hdr_pq_to_edr_fragment")
                edrDesc.colorAttachments[0].pixelFormat = .rgba16Float
                edrPipe = try gpu.makeRenderPipelineState(descriptor: edrDesc)
            } catch { NSLog("[NNRemote] Metal pipeline 初始化失败: \(error)") }
        }
        sdrPipelineState = sdrPipe
        hdrToSdrPipelineState = tmPipe
        edrPipelineState = edrPipe
    }

    public func bind(_ timeline: VideoTimeline?) {
        lock.withLock {
            current?.invalidate()
            current = timeline
            timeline?.setVisible(visible)
            latest = nil
            size = .zero
            scheduleLocked()
        }
    }

    public func clear(through segment: UInt64, timeline: VideoTimeline) {
        lock.withLock {
            guard current === timeline, let old = latest, old.1.segment <= segment else { return }
            latest = nil
            size = .zero
            scheduleLocked()
        }
    }

    public func submit(_ buffer: CVPixelBuffer, id: NNVideoFrameID, timeline: VideoTimeline) {
        lock.withLock {
            guard timeline === current else { return }
            if let prior = latest?.1,
               prior.segment > id.segment || (prior.segment == id.segment && prior.sequence >= id.sequence) { return }
            latest = (buffer, id)
            drawableRetries = 0
            let vis = Self.computeVisibleSourceRect(pixelBuffer: buffer, id: id)
            size = vis.size
            scheduleLocked()
        }
    }

    fileprivate func update(visible: Bool, mode: NNViewScaleMode, edrHeadroom: Float) {
        lock.withLock {
            self.visible = visible
            self.mode = mode
            self.edrHeadroom = max(1.0, edrHeadroom)
            current?.setVisible(visible)
            scheduleLocked()
        }
    }

    public func updateStreamColor(isHdr: Bool, sdrWhiteNits: UInt16?) {
        lock.withLock {
            self.streamIsHdr = isHdr
            if let nits = sdrWhiteNits, nits >= 80 && nits <= 1000 {
                self.sdrWhiteNits = Float(nits)
            } else if isHdr && self.sdrWhiteNits < 80 {
                self.sdrWhiteNits = 203.0
            }
            scheduleLocked()
        }
    }

    /// 结合 `CVImageBufferGetCleanRect` 与网络帧头 `visibleWidth × visibleHeight` 计算统一可见矩形，避免重复裁切（RD-052）。
    private static func computeVisibleSourceRect(pixelBuffer: CVPixelBuffer, id: NNVideoFrameID) -> CGRect {
        let planeW = Double(CVPixelBufferGetWidthOfPlane(pixelBuffer, 0))
        let planeH = Double(CVPixelBufferGetHeightOfPlane(pixelBuffer, 0))
        guard planeW > 0 && planeH > 0 else {
            return CGRect(x: 0, y: 0, width: Double(CVPixelBufferGetWidth(pixelBuffer)), height: Double(CVPixelBufferGetHeight(pixelBuffer)))
        }
        let clean = CVImageBufferGetCleanRect(pixelBuffer)
        let hasCleanCrop = clean.width > 0 && clean.height > 0
            && (clean.width < planeW || clean.height < planeH || clean.origin.x > 0 || clean.origin.y > 0)
        if hasCleanCrop {
            return CGRect(
                x: max(0, min(clean.origin.x, planeW - 1)),
                y: max(0, min(clean.origin.y, planeH - 1)),
                width: min(clean.width, planeW - max(0, clean.origin.x)),
                height: min(clean.height, planeH - max(0, clean.origin.y))
            )
        }
        let vw = Double(id.visibleWidth)
        let vh = Double(id.visibleHeight)
        if vw > 0 && vh > 0 && vw <= planeW && vh <= planeH {
            return CGRect(x: 0, y: 0, width: vw, height: vh)
        }
        return CGRect(x: 0, y: 0, width: planeW, height: planeH)
    }

    private static func isPixelBufferHdrPq(_ pixelBuffer: CVPixelBuffer) -> Bool {
        guard let tf = CVBufferCopyAttachment(pixelBuffer, kCVImageBufferTransferFunctionKey, nil) else {
            return false
        }
        return CFEqual(tf, kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ)
    }

    fileprivate var frameSize: CGSize { lock.withLock { size } }

    private func scheduleLocked() {
        dirty = true
        guard visible, !scheduled else { return }
        scheduled = true
        worker.async { [weak self] in self?.drawLatest() }
    }

    private func drawLatest() {
        autoreleasepool {
            defer {
                lock.withLock {
                    scheduled = false
                    if dirty { scheduleLocked() }
                }
            }
            guard lock.withLock({ visible }), let drawable = metalLayer.nextDrawable() else {
                lock.withLock {
                    dirty = false
                    guard visible, drawableRetries < 2 else { return }
                    drawableRetries += 1
                    worker.asyncAfter(deadline: .now() + .milliseconds(4)) { [weak self] in
                        guard let self else { return }
                        self.lock.withLock { self.scheduleLocked() }
                    }
                }
                return
            }
            // 等到 drawable 可用才取最新画面，阻塞期间不会累计绘制任务。
            let (isVisible, frame, timeline, mode, headroom, sdrWhite, statusHdr) = lock.withLock {
                dirty = false
                return (visible, latest, current, self.mode, edrHeadroom, sdrWhiteNits, streamIsHdr)
            }
            guard isVisible, let queue = commandQueue else { return }
            let rpd = MTLRenderPassDescriptor()
            rpd.colorAttachments[0].texture = drawable.texture
            rpd.colorAttachments[0].loadAction = .clear
            rpd.colorAttachments[0].storeAction = .store
            rpd.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 1)
            guard let (pixelBuffer, id) = frame, let timeline else {
                if let cmd = queue.makeCommandBuffer(), let enc = cmd.makeRenderCommandEncoder(descriptor: rpd) {
                    enc.endEncoding()
                    cmd.present(drawable)
                    cmd.commit()
                }
                return
            }
            guard let cache = textureCache,
                  let epoch = timeline.renderEpoch(id) else { return }

            let pixFmt = CVPixelBufferGetPixelFormatType(pixelBuffer)
            let is10Bit = (pixFmt == kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
                || pixFmt == kCVPixelFormatType_444YpCbCr10BiPlanarVideoRange
                || pixFmt == kCVPixelFormatType_420YpCbCr10BiPlanarFullRange
                || pixFmt == kCVPixelFormatType_444YpCbCr10BiPlanarFullRange)
            let isHdr = is10Bit && (statusHdr || id.codec.is10Bit || Self.isPixelBufferHdrPq(pixelBuffer))

            // 严格按当前 drawable 实际 pixelFormat 原子绑定管线，消除切换瞬间的格式失配
            let pipeline: MTLRenderPipelineState?
            if drawable.texture.pixelFormat == .rgba16Float {
                pipeline = edrPipelineState
            } else if isHdr {
                pipeline = hdrToSdrPipelineState
            } else {
                pipeline = sdrPipelineState
            }
            guard let pipeline else { return }

            let yW = CVPixelBufferGetWidthOfPlane(pixelBuffer, 0)
            let yH = CVPixelBufferGetHeightOfPlane(pixelBuffer, 0)
            let uvW = CVPixelBufferGetWidthOfPlane(pixelBuffer, 1)
            let uvH = CVPixelBufferGetHeightOfPlane(pixelBuffer, 1)
            let yMtlFmt: MTLPixelFormat = is10Bit ? .r16Unorm : .r8Unorm
            let uvMtlFmt: MTLPixelFormat = is10Bit ? .rg16Unorm : .rg8Unorm

            var cvTexY: CVMetalTexture?
            var cvTexUV: CVMetalTexture?
            CVMetalTextureCacheCreateTextureFromImage(
                kCFAllocatorDefault, cache, pixelBuffer, nil, yMtlFmt, yW, yH, 0, &cvTexY
            )
            CVMetalTextureCacheCreateTextureFromImage(
                kCFAllocatorDefault, cache, pixelBuffer, nil, uvMtlFmt, uvW, uvH, 1, &cvTexUV
            )
            guard let cty = cvTexY, let ctuv = cvTexUV,
                  let texY = CVMetalTextureGetTexture(cty),
                  let texUV = CVMetalTextureGetTexture(ctuv),
                  let cmd = queue.makeCommandBuffer(),
                  let enc = cmd.makeRenderCommandEncoder(descriptor: rpd) else { return }

            let dw = max(1.0, Double(drawable.texture.width))
            let dh = max(1.0, Double(drawable.texture.height))
            let planeW = max(1.0, Double(yW))
            let planeH = max(1.0, Double(yH))
            let visRect = Self.computeVisibleSourceRect(pixelBuffer: pixelBuffer, id: id)
            let rects = computeViewRects(dstSize: CGSize(width: dw, height: dh), srcSize: visRect.size, viewScaleMode: mode)

            let x0 = Float(2.0 * Double(rects.dst.minX) / dw - 1.0)
            let x1 = Float(2.0 * Double(rects.dst.maxX) / dw - 1.0)
            // Metal NDC Y 向上 (+1 顶, -1 底)，而 rects.dst 顶为 0、底为 dh
            let yTop = Float(1.0 - 2.0 * Double(rects.dst.minY) / dh)
            let yBot = Float(1.0 - 2.0 * Double(rects.dst.maxY) / dh)
            let u0 = Float((Double(visRect.minX) + Double(rects.src.minX)) / planeW)
            let u1 = Float((Double(visRect.minX) + Double(rects.src.maxX)) / planeW)
            let v0 = Float((Double(visRect.minY) + Double(rects.src.minY)) / planeH)
            let v1 = Float((Double(visRect.minY) + Double(rects.src.maxY)) / planeH)

            var verts = [
                NNQuadVertex(position: SIMD2<Float>(x0, yBot), texCoord: SIMD2<Float>(u0, v1)),
                NNQuadVertex(position: SIMD2<Float>(x1, yBot), texCoord: SIMD2<Float>(u1, v1)),
                NNQuadVertex(position: SIMD2<Float>(x0, yTop), texCoord: SIMD2<Float>(u0, v0)),
                NNQuadVertex(position: SIMD2<Float>(x1, yTop), texCoord: SIMD2<Float>(u1, v0)),
            ]
            var uniforms = NNColorUniforms(
                is10Bit: is10Bit ? 1 : 0,
                isHdrPq: isHdr ? 1 : 0,
                useNearest: mode == .original ? 1 : 0,
                edrHeadroom: headroom,
                sdrWhiteNits: sdrWhite
            )

            enc.setRenderPipelineState(pipeline)
            enc.setVertexBytes(&verts, length: MemoryLayout<NNQuadVertex>.stride * verts.count, index: 0)
            enc.setFragmentBytes(&uniforms, length: MemoryLayout<NNColorUniforms>.stride, index: 0)
            enc.setFragmentTexture(texY, index: 0)
            enc.setFragmentTexture(texUV, index: 1)
            enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
            enc.endEncoding()
            guard timeline.renderEpoch(id) == epoch else { return }
            timeline.submitted(id)
            drawable.addPresentedHandler { drawable in
                timeline.presented(id, epoch: epoch, time: drawable.presentedTime)
            }
            cmd.addCompletedHandler { [pixelBuffer, cty, ctuv] _ in
                withExtendedLifetime((pixelBuffer, cty, ctuv)) {}
            }
            cmd.present(drawable)
            cmd.commit()
        }
    }
}

public final class MetalVideoView: NSView {
    public let renderer: MetalVideoRenderer
    private let metalLayer: CAMetalLayer
    private var inputSeq: UInt64 = 0
    public var windowEpoch: UInt64 = 1
    private let epochLock = NSLock()
    nonisolated(unsafe) private var _geometryEpoch: UInt64 = 1
    public var geometryEpoch: UInt64 {
        get { epochLock.withLock { _geometryEpoch } }
        set { epochLock.withLock { _geometryEpoch = newValue } }
    }
    private var mouseTrackingArea: NSTrackingArea?
    public var viewScaleMode: NNViewScaleMode = .fit {
        didSet { updateDrawable() }
    }
    public var onInputEvent: ((NNInputEvent) -> Void)?
    public var onFilesDropped: (([URL]) -> Void)?

    /// 允许后台视频接收线程收到新帧时立即同步 `geometryEpoch`，避免分辨率/窗口尺寸变化后点击被旧代次拦截。
    nonisolated public func updateGeometryEpoch(_ epoch: UInt64) {
        guard epoch > 0 else { return }
        epochLock.withLock { _geometryEpoch = epoch }
    }

    public override init(frame frameRect: NSRect) {
        let surface = CAMetalLayer()
        metalLayer = surface
        renderer = MetalVideoRenderer(layer: surface)
        super.init(frame: frameRect)
        layer = surface
        wantsLayer = true
        registerForDraggedTypes([.fileURL])
    }

    required init?(coder: NSCoder) { nil }

    public override func layout() {
        super.layout()
        updateDrawable()
    }

    public override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        updateDrawable()
    }

    private var edrLayerActive = false

    public override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        NotificationCenter.default.removeObserver(self, name: NSWindow.didChangeOcclusionStateNotification, object: nil)
        NotificationCenter.default.removeObserver(self, name: NSWindow.didChangeScreenNotification, object: nil)
        NotificationCenter.default.removeObserver(self, name: NSApplication.didChangeScreenParametersNotification, object: nil)
        if let window {
            NotificationCenter.default.addObserver(self, selector: #selector(updateDrawable),
                name: NSWindow.didChangeOcclusionStateNotification, object: window)
            NotificationCenter.default.addObserver(self, selector: #selector(updateDrawable),
                name: NSWindow.didChangeScreenNotification, object: window)
            NotificationCenter.default.addObserver(self, selector: #selector(updateDrawable),
                name: NSApplication.didChangeScreenParametersNotification, object: nil)
        }
        updateDrawable()
    }

    deinit {
        NotificationCenter.default.removeObserver(self)
    }

    @objc public func updateDrawable() {
        let scale = window?.backingScaleFactor ?? 1
        metalLayer.contentsScale = scale
        metalLayer.drawableSize = CGSize(width: max(1, bounds.width * scale), height: max(1, bounds.height * scale))
        // §5.3: 仅依据显示器 Potential EDR 能力锁定 Swapchain 格式，避免拖动亮度滑块时切换 pixelFormat 引起黑闪
        let potentialEdr = window?.screen?.maximumPotentialExtendedDynamicRangeColorComponentValue ?? 1.0
        let currentEdr = window?.screen?.maximumExtendedDynamicRangeColorComponentValue ?? 1.0
        let wantEdr = potentialEdr > 1.0
        if wantEdr != edrLayerActive {
            edrLayerActive = wantEdr
            if wantEdr {
                metalLayer.wantsExtendedDynamicRangeContent = true
                metalLayer.pixelFormat = .rgba16Float
                metalLayer.colorspace = CGColorSpace(name: CGColorSpace.extendedLinearITUR_2020)
            } else {
                metalLayer.wantsExtendedDynamicRangeContent = false
                metalLayer.pixelFormat = .bgra8Unorm
                metalLayer.colorspace = CGColorSpace(name: CGColorSpace.sRGB)
            }
        }
        renderer.update(
            visible: window?.occlusionState.contains(.visible) == true
                && window?.isMiniaturized == false && !bounds.isEmpty,
            mode: viewScaleMode,
            edrHeadroom: Float(max(1.0, currentEdr))
        )
    }

    // MARK: - 本地键鼠输入采集（归一化坐标，保留 0ms 原生硬件光标）

    public override var acceptsFirstResponder: Bool { true }

    public override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    public override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let existing = mouseTrackingArea {
            removeTrackingArea(existing)
        }
        let area = NSTrackingArea(
            rect: bounds,
            options: [.mouseMoved, .activeInKeyWindow, .inVisibleRect],
            owner: self,
            userInfo: nil
        )
        addTrackingArea(area)
        mouseTrackingArea = area
    }

    public override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        guard onFilesDropped != nil,
              sender.draggingPasteboard.canReadObject(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) else {
            return []
        }
        return .copy
    }

    public override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        guard let handler = onFilesDropped,
              let urls = sender.draggingPasteboard.readObjects(
                forClasses: [NSURL.self],
                options: [.urlReadingFileURLsOnly: true]
              ) as? [URL], !urls.isEmpty else {
            return false
        }
        let regularFiles = urls.filter { url in
            var isDir: ObjCBool = false
            return FileManager.default.fileExists(atPath: url.path, isDirectory: &isDir) && !isDir.boolValue
        }
        guard !regularFiles.isEmpty else { return false }
        handler(regularFiles)
        return true
    }

    private func normalizedPoint(for event: NSEvent) -> (Float, Float) {
        let pt = convert(event.locationInWindow, from: nil)
        let scale = max(1.0, window?.backingScaleFactor ?? 1.0)
        let pxX = pt.x * scale
        // AppKit 视图 Y 轴向上，转换为左上角为 (0,0) 的像素坐标
        let pxY = (bounds.height - pt.y) * scale
        let dstSize = CGSize(width: max(1.0, bounds.width * scale), height: max(1.0, bounds.height * scale))

        let frameSz = renderer.frameSize
        let srcSize = (frameSz.width > 1 && frameSz.height > 1) ? frameSz : dstSize
        let rects = computeViewRects(dstSize: dstSize, srcSize: srcSize, viewScaleMode: viewScaleMode)
        let u = max(0.0, min(1.0, (pxX - rects.dst.minX) / max(1.0, rects.dst.width)))
        let v = max(0.0, min(1.0, (pxY - rects.dst.minY) / max(1.0, rects.dst.height)))
        let sx = rects.src.minX + u * rects.src.width
        let sy = rects.src.minY + v * rects.src.height
        return (
            Float(max(0.0, min(1.0, sx / srcSize.width))),
            Float(max(0.0, min(1.0, sy / srcSize.height)))
        )
    }

    private func nextSeq() -> UInt64 {
        inputSeq += 1
        return inputSeq
    }

    public override func mouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        let (nx, ny) = normalizedPoint(for: event)
        onInputEvent?(NNInputEvent(
            windowEpoch: windowEpoch, geometryEpoch: geometryEpoch, inputSeq: nextSeq(),
            actionKind: UInt8(NN_INPUT_MOUSE_DOWN), button: 1, normX: nx, normY: ny
        ))
    }

    public override func mouseUp(with event: NSEvent) {
        let (nx, ny) = normalizedPoint(for: event)
        onInputEvent?(NNInputEvent(
            windowEpoch: windowEpoch, geometryEpoch: geometryEpoch, inputSeq: nextSeq(),
            actionKind: UInt8(NN_INPUT_MOUSE_UP), button: 1, normX: nx, normY: ny
        ))
    }

    public override func rightMouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        let (nx, ny) = normalizedPoint(for: event)
        onInputEvent?(NNInputEvent(
            windowEpoch: windowEpoch, geometryEpoch: geometryEpoch, inputSeq: nextSeq(),
            actionKind: UInt8(NN_INPUT_MOUSE_DOWN), button: 2, normX: nx, normY: ny
        ))
    }

    public override func rightMouseUp(with event: NSEvent) {
        let (nx, ny) = normalizedPoint(for: event)
        onInputEvent?(NNInputEvent(
            windowEpoch: windowEpoch, geometryEpoch: geometryEpoch, inputSeq: nextSeq(),
            actionKind: UInt8(NN_INPUT_MOUSE_UP), button: 2, normX: nx, normY: ny
        ))
    }

    public override func otherMouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        let (nx, ny) = normalizedPoint(for: event)
        onInputEvent?(NNInputEvent(
            windowEpoch: windowEpoch, geometryEpoch: geometryEpoch, inputSeq: nextSeq(),
            actionKind: UInt8(NN_INPUT_MOUSE_DOWN), button: 3, normX: nx, normY: ny
        ))
    }

    public override func otherMouseUp(with event: NSEvent) {
        let (nx, ny) = normalizedPoint(for: event)
        onInputEvent?(NNInputEvent(
            windowEpoch: windowEpoch, geometryEpoch: geometryEpoch, inputSeq: nextSeq(),
            actionKind: UInt8(NN_INPUT_MOUSE_UP), button: 3, normX: nx, normY: ny
        ))
    }

    public override func mouseMoved(with event: NSEvent) {
        let (nx, ny) = normalizedPoint(for: event)
        onInputEvent?(NNInputEvent(
            windowEpoch: windowEpoch, geometryEpoch: geometryEpoch, inputSeq: nextSeq(),
            actionKind: UInt8(NN_INPUT_MOUSE_MOVE), normX: nx, normY: ny
        ))
    }

    public override func mouseDragged(with event: NSEvent) {
        mouseMoved(with: event)
    }

    public override func rightMouseDragged(with event: NSEvent) {
        mouseMoved(with: event)
    }

    public override func otherMouseDragged(with event: NSEvent) {
        mouseMoved(with: event)
    }

    public override func scrollWheel(with event: NSEvent) {
        let (nx, ny) = normalizedPoint(for: event)
        onInputEvent?(NNInputEvent(
            windowEpoch: windowEpoch, geometryEpoch: geometryEpoch, inputSeq: nextSeq(),
            actionKind: UInt8(NN_INPUT_SCROLL),
            normX: nx, normY: ny,
            deltaX: Float(event.scrollingDeltaX), deltaY: Float(event.scrollingDeltaY)
        ))
    }

    public override func keyDown(with event: NSEvent) {
        // 含修饰键（Cmd/Ctrl/Option）的组合快捷键走物理键事件；普通中文/英文输入交由系统 IME 走 insertText
        let mods = event.modifierFlags.intersection([.command, .control, .option])
        if !mods.isEmpty || event.charactersIgnoringModifiers?.first?.isASCII == false {
            if mods.isEmpty, let txt = event.characters, !txt.isEmpty {
                onInputEvent?(NNInputEvent(
                    windowEpoch: windowEpoch, geometryEpoch: geometryEpoch, inputSeq: nextSeq(),
                    actionKind: UInt8(NN_INPUT_IME_COMMIT), utf8Text: txt
                ))
                return
            }
        }
        let hid = nn_macos_keycode_to_hid(event.keyCode);
        guard hid != 0 else { return }
        onInputEvent?(NNInputEvent(
            windowEpoch: windowEpoch, geometryEpoch: geometryEpoch, inputSeq: nextSeq(),
            actionKind: UInt8(NN_INPUT_KEY_DOWN), scancode: hid
        ))
    }

    public override func keyUp(with event: NSEvent) {
        let hid = nn_macos_keycode_to_hid(event.keyCode)
        guard hid != 0 else { return }
        onInputEvent?(NNInputEvent(
            windowEpoch: windowEpoch, geometryEpoch: geometryEpoch, inputSeq: nextSeq(),
            actionKind: UInt8(NN_INPUT_KEY_UP), scancode: hid
        ))
    }

    public override func flagsChanged(with event: NSEvent) {
        let hid = nn_macos_keycode_to_hid(event.keyCode)
        guard hid != 0 else { return }
        let pressed: Bool
        switch event.keyCode {
        case 56, 60: pressed = event.modifierFlags.contains(.shift)
        case 59, 62: pressed = event.modifierFlags.contains(.control)
        case 58, 61: pressed = event.modifierFlags.contains(.option)
        case 55, 54: pressed = event.modifierFlags.contains(.command)
        default: pressed = false
        }
        onInputEvent?(NNInputEvent(
            windowEpoch: windowEpoch, geometryEpoch: geometryEpoch, inputSeq: nextSeq(),
            actionKind: UInt8(pressed ? NN_INPUT_KEY_DOWN : NN_INPUT_KEY_UP),
            scancode: hid
        ))
    }

    /// 0ms 本地 OS 硬件光标形状更新（严禁在主控单窗口模式下回传位置绘制软件光标）。
    public func applyHardwareCursor(_ shape: NNCursorShape, visible: Bool, capturedInVideo: Bool) {
        DispatchQueue.main.async {
            if capturedInVideo || !visible {
                NSCursor.arrow.set()
                return
            }
            switch shape {
            case .arrow: NSCursor.arrow.set()
            case .iBeam: NSCursor.iBeam.set()
            case .pointer: NSCursor.pointingHand.set()
            case .resizeEW: NSCursor.resizeLeftRight.set()
            case .resizeNS: NSCursor.resizeUpDown.set()
            case .crosshair: NSCursor.crosshair.set()
            }
        }
    }
}
