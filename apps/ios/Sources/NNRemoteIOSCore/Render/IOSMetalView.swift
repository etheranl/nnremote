import CoreVideo
import Metal
import MetalKit
import SwiftUI
import UIKit
import CNNCore

/// iOS 零拷贝 NV12 Metal 视频画布视图：
/// - 通过 `CVMetalTextureCache` 直接采样 VideoToolbox 解码出的 NV12 `CVPixelBuffer`；
/// - 支持直触点击与触控板相对拖动两种交互模式、双指滚轮、长按右键；
/// - 原生支持外接蓝牙键盘（`UIKey.keyCode` 直接对应标准 USB HID Usage Page 0x07）与软键盘中文 IME 提交。
public final class IOSMetalCanvasView: MTKView, MTKViewDelegate, UITextFieldDelegate {
    private var commandQueue: MTLCommandQueue?
    private var pipelineState: MTLRenderPipelineState?
    private var textureCache: CVMetalTextureCache?

    private let frameLock = NSLock()
    private var latestPixelBuffer: CVPixelBuffer?
    private var videoWidth: CGFloat = 1920
    private var videoHeight: CGFloat = 1080
    private var inputSeq: UInt64 = 0

    public var windowEpoch: UInt64 = 1
    public var geometryEpoch: UInt64 = 1
    public var trackpadMode: Bool = false
    public var onInputEvent: ((NNIOSInputEvent) -> Void)?

    private var virtualCursor = CGPoint(x: 0.5, y: 0.5)
    private var lastPanPoint: CGPoint?
    private let hiddenImeField = UITextField(frame: .zero)

    private static let shaderSource = """
    #include <metal_stdlib>
    using namespace metal;

    struct VertexOut {
        float4 position [[position]];
        float2 texCoord;
    };

    vertex VertexOut nn_ios_vertex(uint vid [[vertex_id]]) {
        const float2 pos[4] = {
            float2(-1.0, -1.0),
            float2( 1.0, -1.0),
            float2(-1.0,  1.0),
            float2( 1.0,  1.0)
        };
        const float2 uv[4] = {
            float2(0.0, 1.0),
            float2(1.0, 1.0),
            float2(0.0, 0.0),
            float2(1.0, 0.0)
        };
        VertexOut out;
        out.position = float4(pos[vid], 0.0, 1.0);
        out.texCoord = uv[vid];
        return out;
    }

    fragment float4 nn_ios_nv12_fragment(
        VertexOut in [[stage_in]],
        texture2d<float> texY [[texture(0)]],
        texture2d<float> texUV [[texture(1)]]
    ) {
        constexpr sampler s(mag_filter::linear, min_filter::linear, address::clamp_to_edge);
        float y = texY.sample(s, in.texCoord).r;
        float2 uv = texUV.sample(s, in.texCoord).rg;
        float yScaled = (y - (16.0 / 255.0)) * (255.0 / 219.0);
        float cb = (uv.x - 0.5) * (255.0 / 224.0);
        float cr = (uv.y - 0.5) * (255.0 / 224.0);
        float r = yScaled + 1.5748 * cr;
        float g = yScaled - 0.1873 * cb - 0.4681 * cr;
        float b = yScaled + 1.8556 * cb;
        return float4(saturate(float3(r, g, b)), 1.0);
    }
    """

    public init(frame: CGRect) {
        super.init(frame: frame, device: MTLCreateSystemDefaultDevice())
        setupMetal()
        setupGesturesAndIme()
    }

    required init(coder: NSCoder) {
        super.init(coder: coder)
        self.device = MTLCreateSystemDefaultDevice()
        setupMetal()
        setupGesturesAndIme()
    }

    private func setupMetal() {
        self.colorPixelFormat = .bgra8Unorm
        self.clearColor = MTLClearColor(red: 0.03, green: 0.05, blue: 0.10, alpha: 1.0)
        self.isPaused = true
        self.enableSetNeedsDisplay = true
        self.delegate = self

        guard let dev = self.device else { return }
        self.commandQueue = dev.makeCommandQueue()
        CVMetalTextureCacheCreate(kCFAllocatorDefault, nil, dev, nil, &textureCache)

        if let lib = try? dev.makeLibrary(source: Self.shaderSource, options: nil) {
            let desc = MTLRenderPipelineDescriptor()
            desc.vertexFunction = lib.makeFunction(name: "nn_ios_vertex")
            desc.fragmentFunction = lib.makeFunction(name: "nn_ios_nv12_fragment")
            desc.colorAttachments[0].pixelFormat = self.colorPixelFormat
            self.pipelineState = try? dev.makeRenderPipelineState(descriptor: desc)
        }
    }

    private func setupGesturesAndIme() {
        isMultipleTouchEnabled = true
        isUserInteractionEnabled = true

        let tap = UITapGestureRecognizer(target: self, action: #selector(handleSingleTap(_:)))
        addGestureRecognizer(tap)

        let twoFingerTap = UITapGestureRecognizer(target: self, action: #selector(handleRightClickTap(_:)))
        twoFingerTap.numberOfTouchesRequired = 2
        addGestureRecognizer(twoFingerTap)

        let longPress = UILongPressGestureRecognizer(target: self, action: #selector(handleLongPress(_:)))
        longPress.minimumPressDuration = 0.45
        addGestureRecognizer(longPress)

        let pan = UIPanGestureRecognizer(target: self, action: #selector(handleOneFingerPan(_:)))
        pan.minimumNumberOfTouches = 1
        pan.maximumNumberOfTouches = 1
        addGestureRecognizer(pan)

        let scrollPan = UIPanGestureRecognizer(target: self, action: #selector(handleTwoFingerScroll(_:)))
        scrollPan.minimumNumberOfTouches = 2
        scrollPan.maximumNumberOfTouches = 2
        addGestureRecognizer(scrollPan)

        // 隐藏软键盘/中文 IME 输入桥
        hiddenImeField.autocorrectionType = .no
        hiddenImeField.autocapitalizationType = .none
        hiddenImeField.alpha = 0.01
        hiddenImeField.delegate = self
        hiddenImeField.addTarget(self, action: #selector(imeTextChanged), for: .editingChanged)
        addSubview(hiddenImeField)
    }

    public func toggleSoftKeyboard() {
        if hiddenImeField.isFirstResponder {
            hiddenImeField.resignFirstResponder()
        } else {
            hiddenImeField.becomeFirstResponder()
        }
    }

    public func sendRightClickAtCursor() {
        emitMouse(action: UInt8(NN_INPUT_MOUSE_DOWN), button: 2, pt: virtualCursor)
        emitMouse(action: UInt8(NN_INPUT_MOUSE_UP), button: 2, pt: virtualCursor)
    }

    public func submitPixelBuffer(_ pb: CVPixelBuffer) {
        let w = CGFloat(CVPixelBufferGetWidth(pb))
        let h = CGFloat(CVPixelBufferGetHeight(pb))
        frameLock.lock()
        latestPixelBuffer = pb
        if w > 0 && h > 0 {
            videoWidth = w
            videoHeight = h
        }
        frameLock.unlock()
        DispatchQueue.main.async { [weak self] in
            self?.setNeedsDisplay()
        }
    }

    public func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {}

    public func draw(in view: MTKView) {
        frameLock.lock()
        let pb = latestPixelBuffer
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
        CVMetalTextureCacheCreateTextureFromImage(kCFAllocatorDefault, cache, pixelBuffer, nil, .r8Unorm, yW, yH, 0, &cvTexY)
        CVMetalTextureCacheCreateTextureFromImage(kCFAllocatorDefault, cache, pixelBuffer, nil, .rg8Unorm, uvW, uvH, 1, &cvTexUV)
        guard let cty = cvTexY, let ctuv = cvTexUV,
              let texY = CVMetalTextureGetTexture(cty),
              let texUV = CVMetalTextureGetTexture(ctuv),
              let cmd = queue.makeCommandBuffer(),
              let enc = cmd.makeRenderCommandEncoder(descriptor: rpd) else { return }

        enc.setRenderPipelineState(pipeline)
        enc.setFragmentTexture(texY, index: 0)
        enc.setFragmentTexture(texUV, index: 1)
        enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        enc.endEncoding()
        cmd.present(drawable)
        cmd.commit()
    }

    // MARK: - 坐标归一化与手势/键盘事件

    private func nextSeq() -> UInt64 {
        inputSeq += 1
        return inputSeq
    }

    private func normalizedPoint(for loc: CGPoint) -> CGPoint {
        let w = max(1.0, bounds.width)
        let h = max(1.0, bounds.height)
        return CGPoint(
            x: max(0.0, min(1.0, loc.x / w)),
            y: max(0.0, min(1.0, loc.y / h))
        )
    }

    private func emitMouse(action: UInt8, button: UInt8, pt: CGPoint) {
        onInputEvent?(NNIOSInputEvent(
            windowEpoch: windowEpoch,
            geometryEpoch: geometryEpoch,
            inputSeq: nextSeq(),
            actionKind: action,
            button: button,
            normX: Float(pt.x),
            normY: Float(pt.y)
        ))
    }

    @objc private func handleSingleTap(_ g: UITapGestureRecognizer) {
        let pt = trackpadMode ? virtualCursor : normalizedPoint(for: g.location(in: self))
        virtualCursor = pt
        emitMouse(action: UInt8(NN_INPUT_MOUSE_DOWN), button: 1, pt: pt)
        emitMouse(action: UInt8(NN_INPUT_MOUSE_UP), button: 1, pt: pt)
    }

    @objc private func handleRightClickTap(_ g: UITapGestureRecognizer) {
        let pt = trackpadMode ? virtualCursor : normalizedPoint(for: g.location(in: self))
        virtualCursor = pt
        emitMouse(action: UInt8(NN_INPUT_MOUSE_DOWN), button: 2, pt: pt)
        emitMouse(action: UInt8(NN_INPUT_MOUSE_UP), button: 2, pt: pt)
    }

    @objc private func handleLongPress(_ g: UILongPressGestureRecognizer) {
        guard g.state == .began else { return }
        let pt = trackpadMode ? virtualCursor : normalizedPoint(for: g.location(in: self))
        virtualCursor = pt
        emitMouse(action: UInt8(NN_INPUT_MOUSE_DOWN), button: 2, pt: pt)
        emitMouse(action: UInt8(NN_INPUT_MOUSE_UP), button: 2, pt: pt)
    }

    @objc private func handleOneFingerPan(_ g: UIPanGestureRecognizer) {
        let loc = g.location(in: self)
        if trackpadMode {
            switch g.state {
            case .began:
                lastPanPoint = loc
            case .changed:
                if let prev = lastPanPoint {
                    let dx = (loc.x - prev.x) / max(1.0, bounds.width) * 1.35
                    let dy = (loc.y - prev.y) / max(1.0, bounds.height) * 1.35
                    virtualCursor.x = max(0.0, min(1.0, virtualCursor.x + dx))
                    virtualCursor.y = max(0.0, min(1.0, virtualCursor.y + dy))
                    emitMouse(action: UInt8(NN_INPUT_MOUSE_MOVE), button: 0, pt: virtualCursor)
                }
                lastPanPoint = loc
            default:
                lastPanPoint = nil
            }
        } else {
            let pt = normalizedPoint(for: loc)
            virtualCursor = pt
            switch g.state {
            case .began:
                emitMouse(action: UInt8(NN_INPUT_MOUSE_DOWN), button: 1, pt: pt)
            case .changed:
                emitMouse(action: UInt8(NN_INPUT_MOUSE_MOVE), button: 0, pt: pt)
            case .ended, .cancelled:
                emitMouse(action: UInt8(NN_INPUT_MOUSE_UP), button: 1, pt: pt)
            default:
                break
            }
        }
    }

    @objc private func handleTwoFingerScroll(_ g: UIPanGestureRecognizer) {
        let delta = g.translation(in: self)
        g.setTranslation(.zero, in: self)
        onInputEvent?(NNIOSInputEvent(
            windowEpoch: windowEpoch,
            geometryEpoch: geometryEpoch,
            inputSeq: nextSeq(),
            actionKind: UInt8(NN_INPUT_SCROLL),
            normX: Float(virtualCursor.x),
            normY: Float(virtualCursor.y),
            deltaX: Float(delta.x * 0.4),
            deltaY: Float(delta.y * 0.4)
        ))
    }

    // 硬件外接键盘：iOS UIKeyboardHIDUsage 数值即为标准 USB HID Usage Page 0x07！
    public override var canBecomeFirstResponder: Bool { true }

    public override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        for press in presses {
            if let key = press.key {
                let hid = UInt32(key.keyCode.rawValue)
                if hid != 0 {
                    onInputEvent?(NNIOSInputEvent(
                        windowEpoch: windowEpoch, geometryEpoch: geometryEpoch, inputSeq: nextSeq(),
                        actionKind: UInt8(NN_INPUT_KEY_DOWN), scancode: hid
                    ))
                }
            }
        }
    }

    public override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        for press in presses {
            if let key = press.key {
                let hid = UInt32(key.keyCode.rawValue)
                if hid != 0 {
                    onInputEvent?(NNIOSInputEvent(
                        windowEpoch: windowEpoch, geometryEpoch: geometryEpoch, inputSeq: nextSeq(),
                        actionKind: UInt8(NN_INPUT_KEY_UP), scancode: hid
                    ))
                }
            }
        }
    }

    @objc private func imeTextChanged() {
        // 仅在无未决拼音候选（markedTextRange == nil）时提交最终字符，兼容中文输入法
        guard hiddenImeField.markedTextRange == nil,
              let text = hiddenImeField.text, !text.isEmpty else { return }
        hiddenImeField.text = ""
        onInputEvent?(NNIOSInputEvent(
            windowEpoch: windowEpoch, geometryEpoch: geometryEpoch, inputSeq: nextSeq(),
            actionKind: UInt8(NN_INPUT_IME_COMMIT), utf8Text: text
        ))
    }

    public func textFieldShouldReturn(_ textField: UITextField) -> Bool {
        onInputEvent?(NNIOSInputEvent(
            windowEpoch: windowEpoch, geometryEpoch: geometryEpoch, inputSeq: nextSeq(),
            actionKind: UInt8(NN_INPUT_KEY_DOWN), scancode: 0x28
        ))
        onInputEvent?(NNIOSInputEvent(
            windowEpoch: windowEpoch, geometryEpoch: geometryEpoch, inputSeq: nextSeq(),
            actionKind: UInt8(NN_INPUT_KEY_UP), scancode: 0x28
        ))
        return false
    }
}

/// SwiftUI 包装，将 `IOSMetalCanvasView` 嵌入主界面。
public struct IOSMetalVideoRepresentable: UIViewRepresentable {
    public let canvas: IOSMetalCanvasView
    public let trackpadMode: Bool

    public init(canvas: IOSMetalCanvasView, trackpadMode: Bool) {
        self.canvas = canvas
        self.trackpadMode = trackpadMode
    }

    public func makeUIView(context: Context) -> IOSMetalCanvasView {
        canvas.trackpadMode = trackpadMode
        return canvas
    }

    public func updateUIView(_ uiView: IOSMetalCanvasView, context: Context) {
        uiView.trackpadMode = trackpadMode
    }
}
