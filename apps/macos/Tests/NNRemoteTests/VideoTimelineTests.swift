import Foundation
import XCTest
@testable import NNRemoteCore

final class VideoTimelineTests: XCTestCase {
    private let connection = UUID()
    private var now: UInt64 = 0

    private func frame(_ seq: UInt64, segment: UInt64 = 1, config: UInt32 = 1,
                       kind: NNFrameKind = .idrWithConfig, owner: UUID? = nil) -> NNReceivedVideoFrame {
        NNReceivedVideoFrame(connectionID: owner ?? connection, windowEpoch: 10, geometryEpoch: 1,
            codecConfigGen: config, segmentId: segment, frameSeq: seq, ptsUs: seq * 16_667,
            codec: .h264_8Bit, kind: kind, codedWidth: 640, codedHeight: 368, visibleWidth: 640,
            visibleHeight: 360, data: Data([0, 0, 1, 0x65]))
    }

    private func timeline() -> VideoTimeline {
        let t = VideoTimeline(connection: connection, window: 10, clock: { self.now })
        t.setVisible(true)
        return t
    }

    func testCountsOnlyUniqueVisiblePresentations() throws {
        let t = timeline()
        XCTAssertTrue(t.received(frame(1)))
        let id = NNVideoFrameID(frame(1))
        XCTAssertTrue(t.decoded(id, milliseconds: 2))
        let epoch = try XCTUnwrap(t.renderEpoch(id))
        t.presented(id, epoch: epoch, time: 0)
        XCTAssertNil(t.sample().presentedFps)
        t.presented(id, epoch: epoch, time: 2)
        t.presented(id, epoch: epoch, time: 3)
        now = 120_000_000
        XCTAssertTrue(t.received(frame(2, kind: .predicted)))
        now = 1_000_000_000
        let s = t.sample()
        XCTAssertEqual(s.receivedFps, 2)
        XCTAssertEqual(s.decodedFps, 1)
        XCTAssertEqual(s.presentedFps, 1)
        XCTAssertEqual(s.p95Ms, 120)
        XCTAssertEqual(s.stalls, 1)
        t.setVisible(false)
        now += 5_000_000_000
        t.setVisible(true)
        t.presented(id, epoch: epoch, time: 4)
        XCTAssertTrue(t.received(frame(3, kind: .predicted)))
        now += 1_000_000_000
        XCTAssertEqual(t.sample().stalls, 0)
        XCTAssertEqual(t.sample().presentedFps, 0)
        XCTAssertEqual(t.sample().state, .noNewFrame)
        XCTAssertFalse(t.takeKeyframeRequest())
    }

    func testOnlyCurrentSubscriptionAndSegmentMayRenderOrTriggerRecovery() throws {
        let t = timeline()
        XCTAssertTrue(t.takeKeyframeRequest())
        XCTAssertFalse(t.received(frame(1, owner: UUID())))
        XCTAssertFalse(t.received(frame(1, kind: .predicted)))
        XCTAssertTrue(t.received(frame(1)))
        let a = NNVideoFrameID(frame(1))
        XCTAssertFalse(t.received(frame(2, config: 2, kind: .predicted)))
        let second = frame(3, segment: 2, config: 2)
        XCTAssertTrue(t.received(second))
        XCTAssertFalse(t.decoded(a, milliseconds: 1))
        XCTAssertFalse(t.received(frame(4, kind: .predicted)))
        let b = NNVideoFrameID(second)
        XCTAssertTrue(t.decoded(b, milliseconds: 1.5))
        t.lost(a)
        XCTAssertFalse(t.takeKeyframeRequest())
        XCTAssertNotNil(t.renderEpoch(b))
        t.lost(b)
        XCTAssertTrue(t.takeKeyframeRequest())
        XCTAssertFalse(t.takeKeyframeRequest())
        XCTAssertEqual(t.sample().state, .decodingError)
        now += 2_000_000_000
        XCTAssertEqual(t.sample().state, .recovering)
        XCTAssertTrue(t.takeKeyframeRequest())
        now += 4_000_000_000
        XCTAssertEqual(t.sample().state, .resubscribe)
        XCTAssertFalse(t.takeKeyframeRequest())
        t.invalidate()
        XCTAssertNil(t.renderEpoch(b))
        XCTAssertFalse(t.received(frame(5, segment: 3)))
    }

    func testMalformedPictureAndMissingParametersSignalFailure() {
        let decoder = VideoToolboxDecoder(onDecodedFrame: { _, _ in XCTFail("Unexpected image") })
        let picture = frame(1)
        var failures = 0
        decoder.decode(picture) { id, pb, _ in
            XCTAssertEqual(id, NNVideoFrameID(picture))
            XCTAssertNil(pb)
            failures += 1
        }
        XCTAssertEqual(failures, 1)
    }

    func testLateResetNeverClearsNewPresentationOrRequestsAnotherRecovery() throws {
        let t = timeline()
        let one = frame(1)
        let old = NNVideoFrameID(one)
        XCTAssertTrue(t.received(one))
        XCTAssertTrue(t.decoded(old, milliseconds: 1))
        let visibility = try XCTUnwrap(t.renderEpoch(old))
        XCTAssertTrue(t.reset(through: 1))
        XCTAssertFalse(t.reset(through: 1))
        XCTAssertFalse(t.received(frame(2, kind: .predicted)))
        let two = frame(3, segment: 2)
        let current = NNVideoFrameID(two)
        XCTAssertTrue(t.received(two))
        XCTAssertTrue(t.decoded(current, milliseconds: 1))
        XCTAssertFalse(t.reset(through: 1))
        XCTAssertFalse(t.takeKeyframeRequest())
        t.presented(old, epoch: visibility, time: 1)
        t.presented(current, epoch: try XCTUnwrap(t.renderEpoch(current)), time: 2)
        now = 1_000_000_000
        XCTAssertEqual(t.sample().presentedFps, 1)
        XCTAssertFalse(t.needsNewDecoder)
    }
}
