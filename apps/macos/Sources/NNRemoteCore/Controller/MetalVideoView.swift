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

/// 零拷贝 NV12 Metal 视频渲染视图：
/// - 通过 `CVMetalTextureCache` 将 VideoToolbox 解码出的 `CVPixelBuffer` (IOSurface) 直接绑定为 GPU Y/UV 纹理；
/// - 支持等比适应（Fit）/ 铺满裁切（Fill）/ 1:1 原始像素（Original）零失真渲染与精确鼠标坐标逆映射；
/// - 保持本地 0ms 原生 OS 硬件光标（`NSCursor`），采集并投递归一化鼠标/键盘/滚轮/IME 输入事件。
public final class MetalVideoView: MTKView, MTKViewDelegate {
    private var commandQueue: MTLCommandQueue?
    private var pipelineState: MTLRenderPipelineState?
    private var textureCache: CVMetalTextureCache?

    private let frameLock = NSLock()
    private var latestPixelBuffer: CVPixelBuffer?
    private var lastFramePixelSize: CGSize = .zero
    private var redrawScheduled: Bool = false
    private var inputSeq: UInt64 = 0

    public var windowEpoch: UInt64 = 1
    public var geometryEpoch: UInt64 = 1
    public var viewScaleMode: NNViewScaleMode = .fit {
        didSet {
            if oldValue != viewScaleMode {
                needsDisplay = true
            }
        }
    }
    public var onInputEvent: ((NNInputEvent) -> Void)?
    public var onFilesDropped: (([URL]) -> Void)?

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

    vertex VertexOut nn_vertex(uint vid [[vertex_id]], constant VertexIn *verts [[buffer(0)]]) {
        VertexOut out;
        out.position = float4(verts[vid].position, 0.0, 1.0);
        out.texCoord = verts[vid].texCoord;
        return out;
    }

    fragment float4 nn_nv12_fragment(
        VertexOut in [[stage_in]],
        texture2d<float> texY [[texture(0)]],
        texture2d<float> texUV [[texture(1)]]
    ) {
        constexpr sampler s(mag_filter::linear, min_filter::linear, address::clamp_to_edge);
        float y = texY.sample(s, in.texCoord).r;
        float2 uv = texUV.sample(s, in.texCoord).rg;
        // BT.709 video-range YUV -> RGB
        float yScaled = (y - (16.0 / 255.0)) * (255.0 / 219.0);
        float cb = (uv.x - 0.5) * (255.0 / 224.0);
        float cr = (uv.y - 0.5) * (255.0 / 224.0);
        float r = yScaled + 1.5748 * cr;
        float g = yScaled - 0.1873 * cb - 0.4681 * cr;
        float b = yScaled + 1.8556 * cb;
        return float4(saturate(float3(r, g, b)), 1.0);
    }
    """

    public init(frame frameRect: NSRect) {
        let gpu = MTLCreateSystemDefaultDevice()
        super.init(frame: frameRect, device: gpu)
        setupMetal()
    }

    required init(coder: NSCoder) {
        super.init(coder: coder)
        self.device = MTLCreateSystemDefaultDevice()
        setupMetal()
    }

    private func setupMetal() {
        self.colorPixelFormat = .bgra8Unorm
        self.clearColor = MTLClearColor(red: 0, green: 0, blue: 0, alpha: 1)
        self.isPaused = true
        self.enableSetNeedsDisplay = true
        self.delegate = self
        self.registerForDraggedTypes([.fileURL])

        guard let dev = self.device else { return }
        self.commandQueue = dev.makeCommandQueue()
        CVMetalTextureCacheCreate(kCFAllocatorDefault, nil, dev, nil, &textureCache)

        do {
            let lib = try dev.makeLibrary(source: Self.shaderSource, options: nil)
            let desc = MTLRenderPipelineDescriptor()
            desc.vertexFunction = lib.makeFunction(name: "nn_vertex")
            desc.fragmentFunction = lib.makeFunction(name: "nn_nv12_fragment")
            desc.colorAttachments[0].pixelFormat = self.colorPixelFormat
            self.pipelineState = try dev.makeRenderPipelineState(descriptor: desc)
        } catch {
            NSLog("[NNRemote] Metal pipeline 初始化失败: \(error)")
        }
    }

    /// 接收解码器产出的最新 `CVPixelBuffer` 并合并主线程重绘通知（零 CPU 像素拷贝，杜绝高帧率下主线程 RunLoop 风暴）。
    public func submitPixelBuffer(_ pixelBuffer: CVPixelBuffer) {
        let w = CGFloat(CVPixelBufferGetWidthOfPlane(pixelBuffer, 0))
        let h = CGFloat(CVPixelBufferGetHeightOfPlane(pixelBuffer, 0))
        frameLock.lock()
        latestPixelBuffer = pixelBuffer
        lastFramePixelSize = CGSize(width: max(1, w), height: max(1, h))
        let shouldSchedule = !redrawScheduled
        redrawScheduled = true
        frameLock.unlock()
        if shouldSchedule {
            DispatchQueue.main.async { [weak self] in
                self?.needsDisplay = true
            }
        }
    }

    private func computeViewRects(dstSize: CGSize, srcSize: CGSize) -> (src: CGRect, dst: CGRect) {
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

    public func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {
        needsDisplay = true
    }

    public func draw(in view: MTKView) {
        frameLock.lock()
        let pb = latestPixelBuffer
        redrawScheduled = false
        frameLock.unlock()
        guard let pixelBuffer = pb,
              let cache = textureCache,
              let queue = commandQueue,
              let pipeline = pipelineState,
              let drawable = currentDrawable,
              let rpd = currentRenderPassDescriptor else { return }

        let yW = CVPixelBufferGetWidthOfPlane(pixelBuffer, 0)
        let yH = CVPixelBufferGetHeightOfPlane(pixelBuffer, 0)
        let uvW = CVPixelBufferGetWidthOfPlane(pixelBuffer, 1)
        let uvH = CVPixelBufferGetHeightOfPlane(pixelBuffer, 1)

        var cvTexY: CVMetalTexture?
        var cvTexUV: CVMetalTexture?
        CVMetalTextureCacheCreateTextureFromImage(
            kCFAllocatorDefault, cache, pixelBuffer, nil, .r8Unorm, yW, yH, 0, &cvTexY
        )
        CVMetalTextureCacheCreateTextureFromImage(
            kCFAllocatorDefault, cache, pixelBuffer, nil, .rg8Unorm, uvW, uvH, 1, &cvTexUV
        )
        guard let cty = cvTexY, let ctuv = cvTexUV,
              let texY = CVMetalTextureGetTexture(cty),
              let texUV = CVMetalTextureGetTexture(ctuv),
              let cmd = queue.makeCommandBuffer(),
              let enc = cmd.makeRenderCommandEncoder(descriptor: rpd) else { return }

        let dw = max(1.0, Double(drawableSize.width))
        let dh = max(1.0, Double(drawableSize.height))
        let sw = max(1.0, Double(yW))
        let sh = max(1.0, Double(yH))
        let rects = computeViewRects(dstSize: CGSize(width: dw, height: dh), srcSize: CGSize(width: sw, height: sh))

        let x0 = Float(2.0 * Double(rects.dst.minX) / dw - 1.0)
        let x1 = Float(2.0 * Double(rects.dst.maxX) / dw - 1.0)
        // Metal NDC Y 向上 (+1 顶, -1 底)，而 rects.dst 顶为 0、底为 dh
        let yTop = Float(1.0 - 2.0 * Double(rects.dst.minY) / dh)
        let yBot = Float(1.0 - 2.0 * Double(rects.dst.maxY) / dh)
        let u0 = Float(Double(rects.src.minX) / sw)
        let u1 = Float(Double(rects.src.maxX) / sw)
        let v0 = Float(Double(rects.src.minY) / sh)
        let v1 = Float(Double(rects.src.maxY) / sh)

        var verts = [
            NNQuadVertex(position: SIMD2<Float>(x0, yBot), texCoord: SIMD2<Float>(u0, v1)),
            NNQuadVertex(position: SIMD2<Float>(x1, yBot), texCoord: SIMD2<Float>(u1, v1)),
            NNQuadVertex(position: SIMD2<Float>(x0, yTop), texCoord: SIMD2<Float>(u0, v0)),
            NNQuadVertex(position: SIMD2<Float>(x1, yTop), texCoord: SIMD2<Float>(u1, v0)),
        ]

        enc.setRenderPipelineState(pipeline)
        enc.setVertexBytes(&verts, length: MemoryLayout<NNQuadVertex>.stride * verts.count, index: 0)
        enc.setFragmentTexture(texY, index: 0)
        enc.setFragmentTexture(texUV, index: 1)
        enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        enc.endEncoding()
        cmd.present(drawable)
        cmd.commit()
        // 及时回收已释放的 CVMetalTexture 缓存，避免长时间高帧率远控显存/IOSurface 驻留上涨
        CVMetalTextureCacheFlush(cache, 0)
    }

    // MARK: - 本地键鼠输入采集（归一化坐标，保留 0ms 原生硬件光标）

    public override var acceptsFirstResponder: Bool { true }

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

        frameLock.lock()
        let frameSz = lastFramePixelSize
        frameLock.unlock()

        let srcSize = (frameSz.width > 1 && frameSz.height > 1) ? frameSz : dstSize
        let rects = computeViewRects(dstSize: dstSize, srcSize: srcSize)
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
