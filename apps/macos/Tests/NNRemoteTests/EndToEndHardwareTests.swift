import CoreVideo
import Foundation
import XCTest
@testable import NNRemoteCore

final class EndToEndHardwareTests: XCTestCase {
    private func makeTestNV12PixelBuffer(width: Int, height: Int, lumaFill: UInt8) -> CVPixelBuffer {
        var pb: CVPixelBuffer?
        let attrs: [CFString: Any] = [
            kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
            kCVPixelBufferMetalCompatibilityKey: true
        ]
        let status = CVPixelBufferCreate(
            kCFAllocatorDefault,
            width,
            height,
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            attrs as CFDictionary,
            &pb
        )
        XCTAssertEqual(status, kCVReturnSuccess)
        let buffer = pb!
        CVPixelBufferLockBaseAddress(buffer, [])
        if let yBase = CVPixelBufferGetBaseAddressOfPlane(buffer, 0) {
            let stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, 0)
            memset(yBase, Int32(lumaFill), stride * height)
        }
        if let uvBase = CVPixelBufferGetBaseAddressOfPlane(buffer, 1) {
            let stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, 1)
            memset(uvBase, 128, stride * (height / 2))
        }
        CVPixelBufferUnlockBaseAddress(buffer, [])
        return buffer
    }

    private func runHardwareCodecRoundtrip(codec: NNVideoCodec) throws {
        let decodedExp = expectation(description: "VideoToolbox \(codec) 硬件解码输出帧")
        var decodedCount = 0
        var lastWidth = 0
        var lastHeight = 0

        let decoder = VideoToolboxDecoder(onDecodedFrame: { pb, _ in
            decodedCount += 1
            lastWidth = CVPixelBufferGetWidth(pb)
            lastHeight = CVPixelBufferGetHeight(pb)
            if decodedCount == 3 {
                decodedExp.fulfill()
            }
        })

        let encoder = try VideoToolboxEncoder(
            codec: codec,
            visibleWidth: 640,
            visibleHeight: 360,
            bitrateBps: 2_000_000,
            fps: 60
        ) { packet in
            decoder.decode(annexB: packet.annexBData, codec: packet.codec, ptsUs: packet.ptsUs)
        }

        for i in 0..<5 {
            let pb = makeTestNV12PixelBuffer(width: 640, height: 368, lumaFill: UInt8(60 + i * 25))
            encoder.encode(pixelBuffer: pb, ptsUs: UInt64(i) * 16_666)
        }
        encoder.flush()
        decoder.waitForAsynchronousFrames()

        wait(for: [decodedExp], timeout: 5.0)
        XCTAssertGreaterThanOrEqual(decodedCount, 3)
        XCTAssertEqual(lastWidth, 640)
        XCTAssertGreaterThanOrEqual(lastHeight, 360)

        encoder.invalidate()
        decoder.invalidate()
    }

    func testVideoToolboxH264HardwareRoundtrip() throws {
        try runHardwareCodecRoundtrip(codec: .h264_8Bit)
    }

    func testVideoToolboxHEVCHardwareRoundtrip() throws {
        XCTAssertTrue(VideoToolboxEncoder.probeHardwareSupport(codec: .hevc8BitMain))
        try runHardwareCodecRoundtrip(codec: .hevc8BitMain)
    }

    /// 完整端到端联合闭环测试：
    /// 配对票据 + 窗口列表 + 多窗并发订阅 + InputLease + 双向剪贴板 + Swift 硬编 -> Rust QUIC -> Swift 硬解 + 免票据重连！
    func testFullRustQuicAndSwiftVideoToolboxLoopback() throws {
        let tmpRoot = FileManager.default.temporaryDirectory
            .appendingPathComponent("nnremote-e2e-\(UUID().uuidString)", isDirectory: true)
        let hostDir = tmpRoot.appendingPathComponent("host").path
        let ctrlDir = tmpRoot.appendingPathComponent("ctrl").path
        defer { try? FileManager.default.removeItem(at: tmpRoot) }

        guard let runtime = NNRuntime() else {
            XCTFail("创建 Rust NNRuntime 失败")
            return
        }

        final class MockHostDelegate: NNHostDelegate {
            var subscribedEpochs: [UInt64] = []
            var unsubscribedEpochs: [UInt64] = []
            var receivedInputs = 0
            var receivedClipboard: String?

            func hostDidReceiveSubscribe(windowEpoch: UInt64, scopeKind: NNShareScopeKind, targetId: UInt64, codec: NNVideoCodec) {
                subscribedEpochs.append(windowEpoch)
            }
            func hostDidReceiveUnsubscribe(windowEpoch: UInt64) {
                unsubscribedEpochs.append(windowEpoch)
            }
            func hostDidReceiveResize(windowEpoch: UInt64, logicalWidth: UInt32, logicalHeight: UInt32) {}
            func hostDidReceiveKeyFrameRequest(windowEpoch: UInt64, dueToCongestion: Bool) {}
            var onInput: (() -> Void)?
            func hostDidReceiveInput(_ event: NNInputEvent) {
                receivedInputs += 1
                onInput?()
            }
            func hostDidRequestReleaseKeys(_ scancodes: [UInt32]) {}
            func hostDidReceiveClipboardText(_ text: String) {
                receivedClipboard = text
            }
        }

        let hostDelegate = MockHostDelegate()
        guard let host = NNHostBridge(
            runtime: runtime,
            dataDir: hostDir,
            policy: .loopbackOnly,
            supportHevc8Bit: true,
            delegate: hostDelegate
        ) else {
            XCTFail("启动 NNHostBridge 失败")
            return
        }
        defer { host.stop() }

        let hostEndpointId = host.endpointId
        XCTAssertFalse(hostEndpointId.isEmpty)
        let sampleWin = NNRemoteWindowInfo(
            window_id: 777,
            window_epoch: 777,
            app_pid: 999,
            title: "Test App Window",
            logical_rect: .init(x: 0, y: 0, width: 640, height: 360),
            backing_scale: 2.0
        )
        XCTAssertTrue(host.updateWindows([sampleWin]))

        guard let ticket = host.issueTicket(ttlSecs: 60, readOnly: false) else {
            XCTFail("签发一次性票据失败")
            return
        }

        let decodedFrameExp = expectation(description: "经真 QUIC 闭合 GOP 传输并硬解出至少 3 帧")
        let hostClipboardPushExp = expectation(description: "收到 Host 异步推送的剪贴板文本")
        let hostInputExp = expectation(description: "Host 异步收到无阻塞极速输入事件")
        hostDelegate.onInput = { hostInputExp.fulfill() }
        var decodedFrames = 0
        var receivedHostClip: String?

        let decoder = VideoToolboxDecoder(onDecodedFrame: { pb, _ in
            XCTAssertGreaterThanOrEqual(CVPixelBufferGetWidth(pb), 640)
            decodedFrames += 1
            if decodedFrames == 3 {
                decodedFrameExp.fulfill()
            }
        })
        defer { decoder.invalidate() }

        guard let ctrl = NNControllerBridge(
            runtime: runtime,
            dataDir: ctrlDir,
            policy: .loopbackOnly,
            ticket: ticket,
            clientLabel: "xctest-mac",
            supportHevc8Bit: true,
            onVideoFrame: { frame in
                decoder.decode(annexB: frame.data, codec: frame.codec, ptsUs: frame.ptsUs)
            },
            onClipboardText: { text in
                receivedHostClip = text
                hostClipboardPushExp.fulfill()
            }
        ) else {
            XCTFail("NNControllerBridge 连接失败")
            return
        }

        // 1. 验证窗口列表、路径遥测与双向剪贴板
        XCTAssertEqual(ctrl.listWindows().first?.window_id, 777)
        XCTAssertFalse(ctrl.paths().isEmpty)
        XCTAssertTrue(ctrl.sendClipboardText("hello-from-controller"))
        _ = host.sendClipboardText("hello-from-host")

        // 2. 订阅单窗口并获取 InputLease + 投递按键事件
        guard let sub = ctrl.subscribe(scopeKind: .singleWindow, targetId: 777, preferredCodec: .h264_8Bit) else {
            XCTFail("订阅目标窗口失败")
            return
        }
        XCTAssertNotEqual(sub.windowEpoch, 777)
        XCTAssertEqual(sub.codec, .h264_8Bit)
        let captureID = try XCTUnwrap(hostDelegate.subscribedEpochs.first)
        XCTAssertNotEqual(captureID, sub.windowEpoch)
        let status = try XCTUnwrap(ctrl.videoStatus(windowEpoch: sub.windowEpoch))
        XCTAssertFalse(status.confirmed)
        XCTAssertEqual(status.negotiatedLimit, 60)
        XCTAssertNil(status.effectiveFps)
        XCTAssertFalse(ctrl.setStreamPreferences(NNStreamPreferences(maxFps: 30)))
        XCTAssertEqual(ctrl.videoStatus(windowEpoch: sub.windowEpoch)?.lastAccepted, false)
        XCTAssertTrue(ctrl.acquireInputLease(ttlMs: 5000))
        XCTAssertTrue(ctrl.sendInput(NNInputEvent(
            windowEpoch: sub.windowEpoch,
            geometryEpoch: sub.geometryEpoch,
            inputSeq: 1,
            actionKind: 1,
            scancode: 0x04
        )))
        wait(for: [hostInputExp], timeout: 2.0)
        XCTAssertEqual(hostDelegate.receivedInputs, 1)

        // 3. Swift VideoToolbox 硬件编码 5 帧 -> C-ABI 推入 Rust Host -> QUIC -> Controller 解码
        let encoder = try VideoToolboxEncoder(
            codec: sub.codec,
            visibleWidth: 640,
            visibleHeight: 360,
            bitrateBps: 2_500_000,
            fps: 60
        ) { pkt in
            host.pushVideoFrame(
                windowEpoch: captureID,
                geometryEpoch: sub.geometryEpoch,
                codecConfigGen: 1,
                segmentId: pkt.segmentId,
                frameSeq: pkt.frameSeq,
                ptsUs: pkt.ptsUs,
                codec: pkt.codec,
                kind: pkt.kind,
                codedWidth: pkt.codedWidth,
                codedHeight: pkt.codedHeight,
                visibleWidth: pkt.visibleWidth,
                visibleHeight: pkt.visibleHeight,
                payload: pkt.annexBData
            )
        }
        defer { encoder.invalidate() }

        for i in 0..<5 {
            let pb = makeTestNV12PixelBuffer(width: 640, height: 368, lumaFill: UInt8(50 + i * 30))
            encoder.encode(pixelBuffer: pb, ptsUs: UInt64(i) * 16_666)
        }
        encoder.flush()

        wait(for: [decodedFrameExp, hostClipboardPushExp], timeout: 5.0)
        decoder.waitForAsynchronousFrames()
        XCTAssertGreaterThanOrEqual(decodedFrames, 3)
        XCTAssertEqual(receivedHostClip, "hello-from-host")
        XCTAssertEqual(hostDelegate.receivedClipboard, "hello-from-controller")

        // 4. 取消订阅并断开，然后验证一键持久化免票据重连！
        XCTAssertTrue(ctrl.unsubscribe(windowEpoch: sub.windowEpoch))
        XCTAssertTrue(hostDelegate.unsubscribedEpochs.contains(captureID))
        XCTAssertNil(ctrl.videoStatus(windowEpoch: sub.windowEpoch))
        ctrl.disconnect()

        let knownHosts = NNRuntime.loadKnownHosts(dataDir: ctrlDir)
        XCTAssertTrue(knownHosts.contains(where: { $0.host_id == hostEndpointId }))

        guard let reconnected = NNControllerBridge(
            runtime: runtime,
            dataDir: ctrlDir,
            policy: .loopbackOnly,
            persistedHostId: hostEndpointId,
            clientLabel: "xctest-mac-reconnect",
            supportHevc8Bit: true,
            onVideoFrame: { _ in }
        ) else {
            XCTFail("免票据持久化重连失败")
            return
        }
        XCTAssertEqual(reconnected.listWindows().count, 1)
        reconnected.disconnect()
    }

    /// Synthetic buffers only. No ScreenCaptureKit, display, input injection, or external peers.
    /// By default run 24 small frames. NNREMOTE_TEST_4K_FPS selects a 32-second timed sample.
    func testFramePacingOnLoopback() throws {
        final class Source: NNHostDelegate {
            let lock = NSLock()
            var capture: UInt64?
            weak var encoder: VideoToolboxEncoder?
            func hostDidReceiveSubscribe(windowEpoch: UInt64, scopeKind: NNShareScopeKind,
                                         targetId: UInt64, codec: NNVideoCodec) {
                lock.withLock { capture = windowEpoch }
            }
            func hostDidReceiveKeyFrameRequest(windowEpoch: UInt64, dueToCongestion: Bool) {
                let target = lock.withLock { capture == windowEpoch ? encoder : nil }
                target?.requestKeyFrame()
            }
            func hostDidReceiveUnsubscribe(windowEpoch: UInt64) {}
            func hostDidReceiveResize(windowEpoch: UInt64, logicalWidth: UInt32, logicalHeight: UInt32) {}
            func hostDidReceiveInput(_ event: NNInputEvent) { XCTFail("Unexpected input") }
            func hostDidRequestReleaseKeys(_ scancodes: [UInt32]) {}
            func hostDidReceiveClipboardText(_ text: String) { XCTFail("Unexpected clipboard") }
        }
        let env = ProcessInfo.processInfo.environment
        let rate = env["NNREMOTE_TEST_4K_FPS"].flatMap(Int.init)
        let replay = env["NNREMOTE_TEST_VIDEO_REPLAY"] == "1"
        let fps = rate ?? 60
        XCTAssertTrue([24, 30, 60].contains(fps))
        guard [24, 30, 60].contains(fps) else { return }
        let codec: NNVideoCodec = env["NNREMOTE_TEST_4K_CODEC"] == "hevc" ? .hevc8BitMain : .h264_8Bit
        let (width, height) = rate == nil ? (640, 368) : (3840, 2160)
        let count = rate == nil ? 24 : 32 * fps
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("nn-loop-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: dir) }
        let source = Source()
        let runtime = try XCTUnwrap(NNRuntime())
        let host = try XCTUnwrap(NNHostBridge(runtime: runtime, dataDir: dir.appendingPathComponent("sender").path,
            policy: .loopbackOnly, supportHevc8Bit: true, delegate: source))
        defer { host.stop() }
        let ticket = try XCTUnwrap(host.issueTicket(ttlSecs: 90, readOnly: true))
        let state = NSLock()
        var timeline: VideoTimeline?
        let decoder = VideoToolboxDecoder(onDecodedFrame: { _, _ in })
        defer { decoder.invalidate() }
        var decoded = [UInt64]()
        var errors = 0
        let last = expectation(description: "Last synthetic frame reached VideoToolbox")
        let ctrl = try XCTUnwrap(NNControllerBridge(runtime: runtime,
            dataDir: dir.appendingPathComponent("receiver").path, policy: .loopbackOnly, ticket: ticket,
            supportHevc8Bit: true, onVideoFrame: { frame in
                guard let timeline = state.withLock({ timeline }), timeline.received(frame) else { return }
                decoder.decode(frame) { id, image, ms in
                    guard let image, CVPixelBufferGetWidth(image) == width,
                          CVPixelBufferGetHeight(image) == height, timeline.decoded(id, milliseconds: ms) else {
                        state.withLock { errors += 1 }
                        return
                    }
                    state.withLock { decoded.append(id.sequence) }
                    if id.sequence == UInt64(count) { last.fulfill() }
                }
            }))
        defer { ctrl.disconnect() }
        let sub = try XCTUnwrap(ctrl.subscribe(scopeKind: .display, targetId: 0, preferredCodec: codec))
        XCTAssertEqual(sub.codec, codec)
        let localID = try XCTUnwrap(source.lock.withLock { source.capture })
        state.withLock { timeline = VideoTimeline(connection: ctrl.connectionID, window: sub.windowEpoch) }
        func publish(_ pkt: EncodedFramePacket, segment: UInt64, sequence: UInt64, pts: UInt64) {
            host.pushVideoFrame(windowEpoch: localID, geometryEpoch: 1, codecConfigGen: 1,
                segmentId: segment, frameSeq: sequence, ptsUs: pts, codec: pkt.codec,
                kind: pkt.kind, codedWidth: pkt.codedWidth, codedHeight: pkt.codedHeight,
                visibleWidth: pkt.visibleWidth, visibleHeight: pkt.visibleHeight, payload: pkt.annexBData)
        }
        var cached = [EncodedFramePacket]()
        let encoder = try VideoToolboxEncoder(codec: codec, visibleWidth: width, visibleHeight: height,
                                               bitrateBps: 18_000_000, fps: fps) { pkt in
            if replay { state.withLock { cached.append(pkt) } }
            else { publish(pkt, segment: pkt.segmentId, sequence: pkt.frameSeq, pts: pkt.ptsUs) }
        }
        if !replay { source.lock.withLock { source.encoder = encoder } }
        defer { encoder.invalidate() }

        // Each frame differs from the previous one. Reuse immutable buffers to avoid
        // including allocation churn in the sample. These are low complexity pictures.
        let buffers = [48, 88, 128, 168, 208].map {
            makeTestNV12PixelBuffer(width: width, height: height, lumaFill: UInt8($0))
        }
        // Replaying one closed GOP from memory isolates the receiver from the live encoder.
        if replay {
            for i in 0..<fps {
                encoder.encode(pixelBuffer: buffers[i % buffers.count], ptsUs: UInt64(i * 1_000_000 / fps))
            }
            encoder.flush()
        }
        let packets = state.withLock { cached.sorted { $0.frameSeq < $1.frameSeq } }
        if replay {
            XCTAssertEqual(packets.count, fps)
            XCTAssertEqual(packets.first?.kind, .idrWithConfig)
            guard packets.count == fps else { return }
        }
        let pause = DispatchSemaphore(value: 0)
        let start = DispatchTime.now()
        var segment: UInt64 = 0
        var submitTimes = [UInt64]()
        for i in 0..<count {
            let deadline = start + .nanoseconds(i * 1_000_000_000 / fps)
            _ = pause.wait(timeout: deadline)
            let pts = UInt64(i * 1_000_000 / fps)
            let before = DispatchTime.now().uptimeNanoseconds
            if replay {
                let packet = packets[i % fps]
                if packet.kind == .idrWithConfig { segment += 1 }
                publish(packet, segment: segment, sequence: UInt64(i + 1), pts: pts)
            } else {
                encoder.encode(pixelBuffer: buffers[i % buffers.count], ptsUs: pts)
            }
            submitTimes.append(DispatchTime.now().uptimeNanoseconds - before)
        }
        let elapsed = Double(DispatchTime.now().uptimeNanoseconds - start.uptimeNanoseconds) / 1e9
        encoder.flush()
        let flushEnd = Double(DispatchTime.now().uptimeNanoseconds - start.uptimeNanoseconds) / 1e9
        let p95 = Double(submitTimes.sorted()[(count * 95 - 1) / 100]) / 1e6
        print("Pacing replay=\(replay) submit_s=\(elapsed) flush_s=\(flushEnd) submit_p95_ms=\(p95)")
        wait(for: [last], timeout: 4)
        decoder.waitForAsynchronousFrames()
        let (frames, failures) = state.withLock { (decoded, errors) }
        print("Synthetic \(width)x\(height) \(codec) input=\(count) decoded=\(frames.count) errors=\(failures)")
        XCTAssertEqual(failures, 0)
        XCTAssertEqual(frames, frames.sorted())
        XCTAssertEqual(Set(frames).count, frames.count)
        XCTAssertGreaterThanOrEqual(frames.count, count * 95 / 100)
        XCTAssertTrue(ctrl.unsubscribe(windowEpoch: sub.windowEpoch))
    }

    /// 阶段 0 回归测试：P 帧携带独立 PPS（不含 SPS）时不得销毁正在工作的 VTDecompressionSession。
    func testH264PFrameWithStandalonePPSPreservesSession() throws {
        var encoded: [EncodedFramePacket] = []
        let encoder = try VideoToolboxEncoder(
            codec: .h264_8Bit,
            visibleWidth: 640,
            visibleHeight: 360,
            bitrateBps: 2_000_000,
            fps: 60
        ) { pkt in
            encoded.append(pkt)
        }
        for i in 0..<4 {
            let pb = makeTestNV12PixelBuffer(width: 640, height: 368, lumaFill: UInt8(50 + i * 35))
            encoder.encode(pixelBuffer: pb, ptsUs: UInt64(i) * 16_666)
        }
        encoder.flush()
        encoder.invalidate()
        XCTAssertGreaterThanOrEqual(encoded.count, 4)

        let idrNalus = VideoToolboxDecoder.splitAnnexBNalus(encoded[0].annexBData)
        let pps = try XCTUnwrap(idrNalus.first { ($0.first ?? 0) & 0x1F == 8 })

        var decodedCount = 0
        var needsKeyFrameCount = 0
        let decoder = VideoToolboxDecoder(
            onDecodedFrame: { _, _ in decodedCount += 1 },
            onNeedsKeyFrame: { needsKeyFrameCount += 1 }
        )
        defer { decoder.invalidate() }

        // 第 1 帧正常 IDR（含 SPS+PPS+IDR）
        decoder.decode(annexB: encoded[0].annexBData, codec: .h264_8Bit, ptsUs: encoded[0].ptsUs, configGen: 1)
        // 第 2 帧人为前缀单条独立 PPS（不含 SPS），模拟 Intel Arc / 硬件 MFT 输出
        var p1WithStandalonePPS = Data([0, 0, 0, 1])
        p1WithStandalonePPS.append(pps)
        p1WithStandalonePPS.append(encoded[1].annexBData)
        decoder.decode(annexB: p1WithStandalonePPS, codec: .h264_8Bit, ptsUs: encoded[1].ptsUs, configGen: 1)
        // 第 3、4 帧普通 P 帧
        decoder.decode(annexB: encoded[2].annexBData, codec: .h264_8Bit, ptsUs: encoded[2].ptsUs, configGen: 1)
        decoder.decode(annexB: encoded[3].annexBData, codec: .h264_8Bit, ptsUs: encoded[3].ptsUs, configGen: 1)
        decoder.waitForAsynchronousFrames()

        XCTAssertEqual(needsKeyFrameCount, 0)
        XCTAssertEqual(decodedCount, 4)
        XCTAssertEqual(decoder.lastErrorStatus, noErr)
    }

    /// 当设置 NNREMOTE_DECODE_H264_DIR（或 NNREMOTE_DECODE_H264_STREAM）时，解码真实抓包验证零错误与精确分辨率。
    func testDecodeCapturedAnnexBStream() throws {
        let env = ProcessInfo.processInfo.environment
        var packets: [Data] = []
        if let streamPath = env["NNREMOTE_DECODE_H264_STREAM"], !streamPath.isEmpty {
            let raw = try Data(contentsOf: URL(fileURLWithPath: streamPath))
            var offset = 0
            while offset + 4 <= raw.count {
                let len = Int(raw[offset]) << 24 | Int(raw[offset + 1]) << 16
                    | Int(raw[offset + 2]) << 8 | Int(raw[offset + 3])
                offset += 4
                guard len > 0, offset + len <= raw.count else { break }
                packets.append(raw.subdata(in: offset..<(offset + len)))
                offset += len
            }
        } else if let dir = env["NNREMOTE_DECODE_H264_DIR"], !dir.isEmpty {
            for i in 0..<10000 {
                let url = URL(fileURLWithPath: dir).appendingPathComponent("f\(i).h264")
                guard FileManager.default.fileExists(atPath: url.path) else { break }
                packets.append(try Data(contentsOf: url))
            }
        } else {
            return
        }
        XCTAssertFalse(packets.isEmpty)

        let lock = NSLock()
        var decodedCount = 0
        var wrongDimCount = 0
        var needsKeyFrameCount = 0
        let decoder = VideoToolboxDecoder(
            onDecodedFrame: { pb, _ in
                let w = CVPixelBufferGetWidth(pb)
                let h = CVPixelBufferGetHeight(pb)
                lock.withLock {
                    decodedCount += 1
                    if w != 3840 || h != 2160 { wrongDimCount += 1 }
                }
            },
            onNeedsKeyFrame: {
                lock.withLock { needsKeyFrameCount += 1 }
            }
        )
        defer { decoder.invalidate() }

        let t0 = DispatchTime.now().uptimeNanoseconds
        for (idx, pkt) in packets.enumerated() {
            decoder.decode(annexB: pkt, codec: .h264_8Bit, ptsUs: UInt64(idx) * 16_667, configGen: 1)
        }
        decoder.waitForAsynchronousFrames()
        let dtSec = Double(DispatchTime.now().uptimeNanoseconds - t0) / 1e9
        let (ok, badDim, errs) = lock.withLock { (decodedCount, wrongDimCount, needsKeyFrameCount) }
        print("CAPTURED_H264_DECODE total=\(packets.count) decoded=\(ok) wrongDim=\(badDim) errs=\(errs) lastStatus=\(decoder.lastErrorStatus) lastStage=\(decoder.lastErrorStage) dt=\(String(format: "%.3f", dtSec))s fps=\(String(format: "%.2f", Double(ok) / max(dtSec, 0.001)))")
        XCTAssertEqual(errs, 0)
        XCTAssertEqual(badDim, 0)
        XCTAssertEqual(ok, packets.count)
    }

    /// 阶段 2/3A 实测：验证 Apple Silicon M5 VideoToolbox 10-bit Main10 (x420) 与 4:4:4 (444v/x444) 真实硬解探针，
    /// 以及当提供 NNREMOTE_DECODE_MAIN10_STREAM 时验证真实 Windows Intel Arc Main10 码流硬解输出 x420。
    func testHardwareDecodeMain10And444Probes() throws {
        let main10Ok = VideoToolboxDecoder.probeHardwareDecode(codec: .hevc10BitMain10)
        let c444_8Ok = VideoToolboxDecoder.probeHardwareDecode(codec: .hevc8Bit444)
        let c444_10Ok = VideoToolboxDecoder.probeHardwareDecode(codec: .hevc10Bit444)
        print("MAC_VT_HW_PROBES main10=\(main10Ok) hevc8_444=\(c444_8Ok) hevc10_444=\(c444_10Ok)")
        XCTAssertTrue(main10Ok, "Apple Silicon 应支持 HEVC Main10 (x420) 硬件解码")

        let encMain10 = VideoToolboxEncoder.probeHardwareEncode(codec: .hevc10BitMain10, colorSpace: .hdr10PqBt2020)
        let enc444_8 = VideoToolboxEncoder.probeHardwareEncode(codec: .hevc8Bit444, colorSpace: .sdrBt709)
        let enc444_10 = VideoToolboxEncoder.probeHardwareEncode(codec: .hevc10Bit444, colorSpace: .hdr10PqBt2020)
        print("MAC_VT_HW_ENC_PROBES main10_hdr=\(encMain10) hevc8_444=\(enc444_8) hevc10_444_hdr=\(enc444_10)")
        XCTAssertTrue(encMain10, "Apple Silicon 应通过 HEVC Main10 HDR10 闭环硬件编码探测")

        let env = ProcessInfo.processInfo.environment
        if let vplDir = env["NNREMOTE_DECODE_ONEVPL_DIR"], !vplDir.isEmpty {
            let cases: [(String, NNVideoCodec, NNVideoColorSpace, OSType)] = [
                ("main10_hdr.bin", .hevc10BitMain10, .hdr10PqBt2020, kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange),
                ("hevc8_444.bin", .hevc8Bit444, .sdrBt709, kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange),
                ("hevc10_444_hdr.bin", .hevc10Bit444, .hdr10PqBt2020, kCVPixelFormatType_444YpCbCr10BiPlanarVideoRange),
            ]
            for (file, codec, color, expectedFmt) in cases {
                let path = (vplDir as NSString).appendingPathComponent(file)
                let raw = try Data(contentsOf: URL(fileURLWithPath: path))
                var packets: [Data] = []
                var offset = 0
                while offset + 4 <= raw.count {
                    let len = Int(raw[offset]) << 24 | Int(raw[offset + 1]) << 16
                        | Int(raw[offset + 2]) << 8 | Int(raw[offset + 3])
                    offset += 4
                    guard len > 0, offset + len <= raw.count else { break }
                    packets.append(raw.subdata(in: offset..<(offset + len)))
                    offset += len
                }
                XCTAssertFalse(packets.isEmpty, "\(file) 不得为空")
                let sps = try XCTUnwrap(VideoToolboxEncoder.parseHevcSps(annexB: packets[0]), "\(file) 缺少可解析 HEVC SPS")
                XCTAssertTrue(sps.matches(codec: codec, colorSpace: color), "\(file) SPS/VUI 不匹配: \(sps)")
                XCTAssertTrue(
                    VideoToolboxDecoder.verifyHardwareDecodeOnce(
                        annexB: packets[0],
                        codec: codec,
                        expectedPixelFormat: expectedFmt
                    ),
                    "\(file) 首帧必须纯硬解并输出预期像素格式"
                )
                let lock = NSLock()
                var decoded = 0
                var wrongFmt = 0
                var wrongDim = 0
                var errs = 0
                let decoder = VideoToolboxDecoder(
                    onDecodedFrame: { pb, _ in
                        let fmt = CVPixelBufferGetPixelFormatType(pb)
                        let w = CVPixelBufferGetWidth(pb)
                        let h = CVPixelBufferGetHeight(pb)
                        lock.withLock {
                            decoded += 1
                            if fmt != expectedFmt { wrongFmt += 1 }
                            if w != 3840 || h != 2160 { wrongDim += 1 }
                        }
                    },
                    onNeedsKeyFrame: { lock.withLock { errs += 1 } }
                )
                defer { decoder.invalidate() }
                for (idx, pkt) in packets.enumerated() {
                    decoder.decode(annexB: pkt, codec: codec, ptsUs: UInt64(idx) * 6_944, configGen: 1)
                }
                decoder.waitForAsynchronousFrames()
                print("ONEVPL_TO_MAC_DECODE file=\(file) total=\(packets.count) decoded=\(decoded) wrongFmt=\(wrongFmt) wrongDim=\(wrongDim) errs=\(errs)")
                XCTAssertEqual(errs, 0)
                XCTAssertEqual(wrongFmt, 0)
                XCTAssertEqual(wrongDim, 0)
                XCTAssertEqual(decoded, packets.count)
            }
        }
        if let streamPath = env["NNREMOTE_DECODE_MAIN10_STREAM"], !streamPath.isEmpty {
            let raw = try Data(contentsOf: URL(fileURLWithPath: streamPath))
            var packets: [Data] = []
            var offset = 0
            while offset + 4 <= raw.count {
                let len = Int(raw[offset]) << 24 | Int(raw[offset + 1]) << 16
                    | Int(raw[offset + 2]) << 8 | Int(raw[offset + 3])
                offset += 4
                guard len > 0, offset + len <= raw.count else { break }
                packets.append(raw.subdata(in: offset..<(offset + len)))
                offset += len
            }
            XCTAssertFalse(packets.isEmpty)
            // 校验首帧 IDR 通过纯硬件 RequireHardwareAcceleratedVideoDecoder 解出 x420
            XCTAssertTrue(
                VideoToolboxDecoder.verifyHardwareDecodeOnce(
                    annexB: packets[0],
                    codec: .hevc10BitMain10,
                    expectedPixelFormat: kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
                ),
                "真实 Intel Arc Main10 首帧必须纯硬解并输出 x420"
            )
            let lock = NSLock()
            var decoded = 0
            var wrongFmt = 0
            var wrongDim = 0
            var errs = 0
            let decoder = VideoToolboxDecoder(
                onDecodedFrame: { pb, _ in
                    let fmt = CVPixelBufferGetPixelFormatType(pb)
                    let w = CVPixelBufferGetWidth(pb)
                    let h = CVPixelBufferGetHeight(pb)
                    lock.withLock {
                        decoded += 1
                        if fmt != kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange { wrongFmt += 1 }
                        if w != 3840 || h != 2160 { wrongDim += 1 }
                    }
                },
                onNeedsKeyFrame: {
                    lock.withLock { errs += 1 }
                }
            )
            defer { decoder.invalidate() }
            for (idx, pkt) in packets.enumerated() {
                decoder.decode(annexB: pkt, codec: .hevc10BitMain10, ptsUs: UInt64(idx) * 16_667, configGen: 1)
            }
            decoder.waitForAsynchronousFrames()
            print("CAPTURED_MAIN10_DECODE total=\(packets.count) decoded=\(decoded) wrongFmt=\(wrongFmt) wrongDim=\(wrongDim) errs=\(errs)")
            XCTAssertEqual(errs, 0)
            XCTAssertEqual(wrongFmt, 0)
            XCTAssertEqual(wrongDim, 0)
            XCTAssertEqual(decoded, packets.count)
        }
    }

    /// 阶段 3A 端到端回归：确认式 v2 Host C-ABI（prepareCapture / activateCapture / per-target bitrate / notifyDisplayColorChange）
    /// 与非 16 对齐尺寸（1910×1074 -> 编码 1920×1088 -> RD-052 可见裁剪）及 4:4:4 热切验证。
    func testConfirmedV2HostLoopbackAndNonAlignedVisibleRect() throws {
        final class V2TestDelegate: NNHostDelegate {
            let lock = NSLock()
            var preparedSpecs: [NNHostCaptureSpec] = []
            var activatedSpecs: [NNHostCaptureSpec] = []
            var targetBitrates: [(UInt64, UInt32)] = []
            var displayState = NNTargetDisplayState(hdrActive: true, sdrWhiteNits: 203, maxLuminanceNits: 1000)

            func hostDidReceiveSubscribe(windowEpoch: UInt64, scopeKind: NNShareScopeKind, targetId: UInt64, codec: NNVideoCodec) {}
            func hostDidReceiveUnsubscribe(windowEpoch: UInt64) {}
            func hostDidReceiveResize(windowEpoch: UInt64, logicalWidth: UInt32, logicalHeight: UInt32) {}
            func hostDidReceiveKeyFrameRequest(windowEpoch: UInt64, dueToCongestion: Bool) {}
            func hostDidReceiveInput(_ event: NNInputEvent) {}
            func hostDidRequestReleaseKeys(_ scancodes: [UInt32]) {}
            func hostDidReceiveClipboardText(_ text: String) {}
            func hostPrepareCapture(_ spec: NNHostCaptureSpec) -> Bool {
                lock.withLock { preparedSpecs.append(spec) }
                return true
            }
            func hostCancelPreparedCapture(captureId: UInt64) {}
            func hostActivateCapture(_ spec: NNHostCaptureSpec) {
                lock.withLock { activatedSpecs.append(spec) }
            }
            func hostDidUpdateTargetBitrate(captureId: UInt64, bitrateBps: UInt32, fecRedundancyPct: UInt8) {
                lock.withLock { targetBitrates.append((captureId, bitrateBps)) }
            }
            func hostQueryDisplayState(scopeKind: NNShareScopeKind, targetId: UInt64) -> NNTargetDisplayState {
                lock.withLock { displayState }
            }
        }

        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("nn-v2-loop-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: dir) }
        let runtime = try XCTUnwrap(NNRuntime())
        let del = V2TestDelegate()
        let caps = NNCodecCapabilities(
            h264_8bit: true,
            hevc_8bit_main: true,
            hevc_10bit_main10: true,
            max_width: 3840,
            max_height: 2160,
            max_fps: 144,
            hevc_8bit_444: true,
            hevc_10bit_444: true,
            hdr10_pq: true,
            max_bitrate_mbps: 500,
            max_fps_444: 144,
            max_fps_hdr10: 144
        )
        let host = try XCTUnwrap(NNHostBridge(
            runtime: runtime,
            dataDir: dir.appendingPathComponent("host").path,
            policy: .loopbackOnly,
            supportHevc8Bit: true,
            capabilities: caps,
            confirmedV2: true,
            delegate: del
        ))
        defer { host.stop() }
        let ticket = try XCTUnwrap(host.issueTicket(ttlSecs: 60, readOnly: false))

        let stateLock = NSLock()
        var decodedFrames = 0
        var lastVisible: (UInt16, UInt16) = (0, 0)
        var lastCoded: (UInt16, UInt16) = (0, 0)
        let gotFrame = expectation(description: "Received & decoded non-16-aligned v2 frame")
        let decoder = VideoToolboxDecoder(onDecodedFrame: { pb, _ in
            let w = CVPixelBufferGetWidth(pb)
            let h = CVPixelBufferGetHeight(pb)
            guard w == 1920, h == 1088 else { return }
            stateLock.withLock {
                decodedFrames += 1
                if decodedFrames == 1 { gotFrame.fulfill() }
            }
        })
        defer { decoder.invalidate() }

        let ctrl = try XCTUnwrap(NNControllerBridge(
            runtime: runtime,
            dataDir: dir.appendingPathComponent("ctrl").path,
            policy: .loopbackOnly,
            ticket: ticket,
            supportHevc8Bit: true,
            capabilities: caps,
            onVideoFrame: { frame in
                stateLock.withLock {
                    lastVisible = (frame.visibleWidth, frame.visibleHeight)
                    lastCoded = (frame.codedWidth, frame.codedHeight)
                }
                decoder.decode(annexB: frame.data, codec: frame.codec, ptsUs: frame.ptsUs, configGen: frame.codecConfigGen)
            }
        ))
        defer { ctrl.disconnect() }

        let sub = try XCTUnwrap(ctrl.subscribe(scopeKind: .display, targetId: 0, preferredCodec: .hevc8BitMain))
        let status = try XCTUnwrap(ctrl.videoStatus(windowEpoch: sub.windowEpoch))
        XCTAssertTrue(status.confirmed, "确认式 v2 Host 必须返回 confirmed == true")
        XCTAssertGreaterThanOrEqual(try XCTUnwrap(status.peerMinor), UInt16(2), "确认式 v2+ Host 必须协商 PROTOCOL_MINOR >= 2")

        let activeSpec = try XCTUnwrap(del.lock.withLock { del.activatedSpecs.last })
        XCTAssertEqual(activeSpec.codec, .hevc8BitMain)

        // RD-052: 发送非 16 对齐分辨率（visible 1910×1074, coded 1920×1088）验证裁剪元数据保真
        let enc = try VideoToolboxEncoder(
            codec: .hevc8BitMain,
            visibleWidth: 1910,
            visibleHeight: 1074,
            bitrateBps: 16_000_000,
            fps: 60
        ) { pkt in
            host.pushVideoFrame(
                windowEpoch: activeSpec.captureId,
                geometryEpoch: 1,
                codecConfigGen: 1,
                segmentId: pkt.segmentId,
                frameSeq: pkt.frameSeq,
                ptsUs: pkt.ptsUs,
                codec: pkt.codec,
                kind: pkt.kind,
                codedWidth: pkt.codedWidth,
                codedHeight: pkt.codedHeight,
                visibleWidth: pkt.visibleWidth,
                visibleHeight: pkt.visibleHeight,
                payload: pkt.annexBData
            )
        }
        defer { enc.invalidate() }
        let pb = makeTestNV12PixelBuffer(width: 1920, height: 1088, lumaFill: 140)
        enc.requestKeyFrame()
        enc.encode(pixelBuffer: pb, ptsUs: 1000)
        enc.flush()

        wait(for: [gotFrame], timeout: 3.0)
        decoder.waitForAsynchronousFrames()
        let (vis, cod) = stateLock.withLock { (lastVisible, lastCoded) }
        XCTAssertEqual(vis.0, 1910)
        XCTAssertEqual(vis.1, 1074)
        XCTAssertEqual(cod.0, 1920)
        XCTAssertEqual(cod.1, 1088)

        // 热切 4:4:4 + HDR10 偏好（需先持有输入控制租约）-> 触发确认式 prepareCapture + activateCapture 升级到 hevc10Bit444 + hdr10PqBt2020
        XCTAssertTrue(ctrl.acquireInputLease(ttlMs: 5000))
        XCTAssertTrue(ctrl.setStreamPreferences(NNStreamPreferences(
            maxFps: 144,
            maxBitrateMbps: 250,
            showRemoteCursor: false,
            prefer444: true,
            preferHdr: true
        )))
        let upgraded = try XCTUnwrap(del.lock.withLock { del.activatedSpecs.last })
        XCTAssertEqual(upgraded.codec, .hevc10Bit444)
        XCTAssertEqual(upgraded.colorSpace, .hdr10PqBt2020)
        XCTAssertEqual(upgraded.maxFps, 144)

        // 显示器 HDR 状态动态变化通知通路可用
        XCTAssertTrue(host.notifyDisplayColorChange(
            scopeKind: .display,
            targetId: 0,
            state: NNTargetDisplayState(hdrActive: false, sdrWhiteNits: 203, maxLuminanceNits: 0)
        ))
        XCTAssertTrue(ctrl.unsubscribe(windowEpoch: sub.windowEpoch))
    }
}
