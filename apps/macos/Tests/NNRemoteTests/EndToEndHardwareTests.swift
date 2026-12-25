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
        XCTAssertEqual(sub.windowEpoch, 777)
        XCTAssertEqual(sub.codec, .h264_8Bit)
        XCTAssertTrue(hostDelegate.subscribedEpochs.contains(777))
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
                windowEpoch: sub.windowEpoch,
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
        XCTAssertTrue(hostDelegate.unsubscribedEpochs.contains(777))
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
}
