import Foundation
import CNNCore

/// 本地连接标识不跨网络。段、配置和帧号必须一直跟随像素缓冲到 drawable。
public struct NNVideoFrameID: Equatable, Sendable {
    let connection: UUID
    let window: UInt64
    let geometry: UInt64
    let segment: UInt64
    let config: UInt32
    let sequence: UInt64
    public let codec: NNVideoCodec
    public let isIdr: Bool
    public let visibleWidth: UInt16
    public let visibleHeight: UInt16

    init(_ f: NNReceivedVideoFrame) {
        connection = f.connectionID
        window = f.windowEpoch
        geometry = f.geometryEpoch
        segment = f.segmentId
        config = f.codecConfigGen
        sequence = f.frameSeq
        codec = f.codec
        isIdr = f.kind == .idrWithConfig
        visibleWidth = f.visibleWidth
        visibleHeight = f.visibleHeight
    }

    func sameSegment(_ other: Self) -> Bool {
        connection == other.connection && window == other.window && geometry == other.geometry
            && segment == other.segment && config == other.config
    }
}

public enum NNPlaybackState: Sendable {
    case waiting, playing, noNewFrame, decodingError, recovering, resubscribe, disconnected
}

/// 一次订阅一个实例。回调只持有旧实例，重绑后无法污染新订阅的统计或请求。
public final class VideoTimeline: @unchecked Sendable {
    private let lock = NSLock()
    private let connection: UUID
    private let window: UInt64
    private let clock: () -> UInt64
    private var active = true
    private var visible = false
    private var visibilityEpoch: UInt64 = 0
    private var newest: NNVideoFrameID?
    private var decoded: NNVideoFrameID?
    private var presented: NNVideoFrameID?
    private var lastArrival: UInt64?
    private var lastVisibleArrival: UInt64?
    private var waitingSince: UInt64?
    private var nextRequest: UInt64?
    private var failed = false
    private var brokenThrough: UInt64?
    private var windowStart: UInt64
    private var rx = 0, dec = 0, shown = 0
    private var bytes = 0
    private var decodeMs = 0.0
    private var width: UInt16 = 0, height: UInt16 = 0
    private var codec: NNVideoCodec = .h264_8Bit
    private var gaps = [UInt64]()
    private var gapIndex = 0
    private var stalls = 0
    private var rates = (rx: 0.0, dec: 0.0, shown: 0.0, bps: UInt64(0))
    private var hasPresentation = false
    /// RD-056: 追踪同一 `(config, codec)` 上连续异步硬解失败的 IDR 次数，达 2 次时触发排除降级上报。
    private var failedIdrGen: UInt32 = 0
    private var failedIdrCodec: NNVideoCodec = .h264_8Bit
    private var failedIdrStreak: Int = 0
    private var reportedFailureGen: UInt32 = 0
    private var pendingFailureReport: (UInt32, NNVideoCodec)?

    public init(connection: UUID, window: UInt64,
                clock: @escaping () -> UInt64 = { DispatchTime.now().uptimeNanoseconds }) {
        self.connection = connection
        self.window = window
        self.clock = clock
        let now = clock()
        windowStart = now
        waitingSince = now
        nextRequest = now
        gaps.reserveCapacity(240)
    }

    public func invalidate() {
        lock.withLock {
            active = false
            nextRequest = nil
            visibilityEpoch &+= 1
        }
    }

    public func setVisible(_ value: Bool) {
        lock.withLock {
            guard visible != value else { return }
            visible = value
            visibilityEpoch &+= 1
            lastVisibleArrival = nil
            gaps.removeAll(keepingCapacity: true)
            gapIndex = 0
            stalls = 0
            rx = 0; dec = 0; shown = 0; bytes = 0
            rates = (0, 0, 0, 0)
            windowStart = clock()
        }
    }

    @discardableResult
    public func received(_ f: NNReceivedVideoFrame) -> Bool {
        lock.withLock {
            let id = NNVideoFrameID(f)
            guard active, id.connection == connection, id.window == window else { return false }
            if let brokenThrough, id.segment <= brokenThrough { return false }
            if let prior = newest {
                guard id.segment >= prior.segment, id.geometry >= prior.geometry, id.config >= prior.config else {
                    return false
                }
                if id.segment == prior.segment {
                    guard !failed, id.sameSegment(prior), id.sequence > prior.sequence else { return false }
                } else if f.kind != .idrWithConfig { return false }
            } else if f.kind != .idrWithConfig { return false }
            if f.kind == .idrWithConfig {
                if failed { lastVisibleArrival = nil }
                failed = false
            }
            newest = id
            let now = clock()
            lastArrival = now
            if visible {
                if let previous = lastVisibleArrival, now >= previous {
                    let gap = now - previous
                    if gap > 100_000_000 { stalls += 1 }
                    if gaps.count < 240 { gaps.append(gap) }
                    else { gaps[gapIndex] = gap; gapIndex = (gapIndex + 1) % 240 }
                }
                lastVisibleArrival = now
            }
            rx += 1
            bytes += f.data.count
            codec = f.codec
            width = f.visibleWidth
            height = f.visibleHeight
            return true
        }
    }

    private func matches(_ id: NNVideoFrameID) -> Bool {
        active && !failed && newest?.sameSegment(id) == true && id.sequence <= (newest?.sequence ?? 0)
    }

    /// 解码回调可异步乱序。只交付比已显示候选更新的帧。
    public func decoded(_ id: NNVideoFrameID, milliseconds: Double) -> Bool {
        lock.withLock {
            guard matches(id) else { return false }
            if let prior = decoded, id.sameSegment(prior), id.sequence <= prior.sequence { return false }
            decoded = id
            dec += 1
            nn_video_trace_if_available(1, window, id.segment, id.sequence, UInt64(max(0, min(milliseconds * 1000, 1e12))))
            decodeMs = decodeMs == 0 ? milliseconds : decodeMs * 0.8 + milliseconds * 0.2
            waitingSince = nil
            nextRequest = nil
            if id.isIdr {
                failedIdrStreak = 0
            }
            return true
        }
    }

    func renderEpoch(_ id: NNVideoFrameID) -> UInt64? {
        lock.withLock { visible && matches(id) && decoded == id ? visibilityEpoch : nil }
    }

    func presented(_ id: NNVideoFrameID, epoch: UInt64, time: Double) {
        guard time.isFinite, time > 0 else { return }
        lock.withLock {
            guard visible, epoch == visibilityEpoch, matches(id) else { return }
            if let prior = presented, prior.sameSegment(id), prior.sequence >= id.sequence { return }
            presented = id
            hasPresentation = true
            shown += 1
            nn_video_trace_if_available(2, window, id.segment, id.sequence, UInt64(min(time * 1e6, 1e18)))
        }
    }

    public var needsNewDecoder: Bool { lock.withLock { failed } }

    /// A late reset cannot invalidate a newer verified segment.
    @discardableResult
    public func reset(through segment: UInt64) -> Bool {
        lock.withLock {
            guard active, segment >= (newest?.segment ?? 0),
                  brokenThrough == nil || segment > brokenThrough! else { return false }
            brokenThrough = segment
            failLocked()
            return true
        }
    }

    public func submitted(_ id: NNVideoFrameID) {
        nn_video_trace_if_available(3, window, id.segment, id.sequence, 0)
    }

    public func lost(_ id: NNVideoFrameID? = nil) {
        lock.withLock {
            guard active else { return }
            if let id {
                guard newest?.sameSegment(id) == true else { return }
                if let decoded, id.sameSegment(decoded), id.sequence < decoded.sequence { return }
                if id.isIdr {
                    if id.config == failedIdrGen && id.codec == failedIdrCodec {
                        failedIdrStreak += 1
                    } else {
                        failedIdrGen = id.config
                        failedIdrCodec = id.codec
                        failedIdrStreak = 1
                    }
                    if failedIdrStreak >= 2 && reportedFailureGen != id.config {
                        reportedFailureGen = id.config
                        pendingFailureReport = (id.config, id.codec)
                    }
                }
            }
            failLocked()
        }
    }

    /// 读取并消费待上报的 RD-056 连续 2 个 IDR 硬解失败记录（仅触发一次直到配置代递增）。
    public func takeDecodeFailureReport() -> (configGen: UInt32, codec: NNVideoCodec)? {
        lock.withLock {
            guard active, let report = pendingFailureReport else { return nil }
            pendingFailureReport = nil
            return report
        }
    }

    private func failLocked() {
        guard !failed else { return }
        failed = true
        let now = clock()
        if waitingSince == nil { waitingSince = now }
        if nextRequest == nil { nextRequest = now }
        lastVisibleArrival = nil
    }

    /// 由控制线程调用，禁止在 VideoToolbox 回调里阻塞等待 RPC。
    public func takeKeyframeRequest() -> Bool {
        lock.withLock {
            let now = clock()
            guard active, let due = nextRequest, let start = waitingSince, now >= due,
                  now < start + 6_000_000_000 else { return false }
            nextRequest = now + 2_000_000_000
            return true
        }
    }

    public struct Sample {
        public let receivedFps: Double
        public let decodedFps: Double
        public let presentedFps: Double?
        public let decodeMs: Double
        public let videoBps: UInt64
        public let codecName: String
        public let width: UInt16
        public let height: UInt16
        public let p95Ms: Double?
        public let stalls: Int
        public let state: NNPlaybackState
    }

    public func sample() -> Sample {
        lock.withLock {
            let now = clock()
            let dt = Double(now - windowStart) / 1e9
            if dt >= 0.45 {
                rates = (Double(rx) / dt, Double(dec) / dt, Double(shown) / dt, UInt64(Double(bytes) * 8 / dt))
                rx = 0; dec = 0; shown = 0; bytes = 0
                windowStart = now
            }
            let name: String = switch codec {
            case .h264_8Bit: "H.264"
            case .hevc8BitMain: "HEVC"
            case .hevc10BitMain10: "HEVC 10b"
            case .hevc8Bit444: "HEVC 4:4:4"
            case .hevc10Bit444: "HEVC 10b 4:4:4"
            }
            let state: NNPlaybackState
            if !active { state = .disconnected }
            else if let since = waitingSince {
                let age = now - since
                if age >= 6_000_000_000 { state = .resubscribe }
                else if age >= 2_000_000_000 { state = .recovering }
                else { state = failed ? .decodingError : .waiting }
            } else if let last = lastArrival, now - last >= 1_000_000_000 { state = .noNewFrame }
            else { state = .playing }
            let p95 = gaps.isEmpty ? nil : Double(gaps.sorted()[(gaps.count * 95 - 1) / 100]) / 1e6
            return Sample(
                receivedFps: rates.rx, decodedFps: rates.dec,
                presentedFps: hasPresentation && visible ? rates.shown : nil,
                decodeMs: decodeMs, videoBps: rates.bps, codecName: name, width: width, height: height,
                p95Ms: p95, stalls: stalls, state: state
            )
        }
    }
}
