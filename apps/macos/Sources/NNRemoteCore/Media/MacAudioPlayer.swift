import AVFoundation
import Foundation

/// macOS 控制端低延迟系统音频播放器（`AVAudioEngine` + `AVAudioPlayerNode`）：
/// - 接收 `nn-core` 解码出的 48 kHz 交错 `Int16` PCM 20ms 音频帧；
/// - 有界队列（最多缓冲 4 帧 ≈ 80ms），弱网抖动后自动丢弃过旧包，保证音画同步不累积延迟。
public final class MacAudioPlayer {
    private let lock = NSLock()
    private let engine = AVAudioEngine()
    private let player = AVAudioPlayerNode()
    private var activeFormat: AVAudioFormat?
    private var started: Bool = false
    private var muted: Bool = false
    private var queuedBuffers: Int = 0
    private let maxQueuedBuffers: Int = 4

    public init() {}

    public func setMuted(_ isMuted: Bool) {
        lock.lock()
        muted = isMuted
        lock.unlock()
    }

    public func enqueuePcm(sampleRate: UInt32, channels: UInt8, samples: UnsafePointer<Int16>, sampleCount: Int) {
        guard sampleCount > 0, channels == 1 || channels == 2, sampleRate >= 8_000 else { return }

        lock.lock()
        if muted || queuedBuffers >= maxQueuedBuffers {
            lock.unlock()
            return
        }
        let ch = Int(channels)
        let frameCount = sampleCount / ch
        guard frameCount > 0 else {
            lock.unlock()
            return
        }

        if !started || activeFormat == nil
            || Int(activeFormat?.sampleRate ?? 0) != Int(sampleRate)
            || Int(activeFormat?.channelCount ?? 0) != ch
        {
            restartEngineLocked(sampleRate: Double(sampleRate), channels: AVAudioChannelCount(ch))
        }
        guard started, let fmt = activeFormat,
              let buf = AVAudioPCMBuffer(pcmFormat: fmt, frameCapacity: AVAudioFrameCount(frameCount)),
              let chData = buf.floatChannelData else {
            lock.unlock()
            return
        }

        buf.frameLength = AVAudioFrameCount(frameCount)
        let scale: Float = 1.0 / 32768.0
        for f in 0..<frameCount {
            let base = f * ch
            for c in 0..<ch {
                chData[c][f] = Float(samples[base + c]) * scale
            }
        }
        queuedBuffers += 1
        lock.unlock()

        player.scheduleBuffer(buf, completionCallbackType: .dataPlayedBack) { [weak self] _ in
            guard let self else { return }
            self.lock.lock()
            self.queuedBuffers = max(0, self.queuedBuffers - 1)
            self.lock.unlock()
        }
        if !player.isPlaying {
            player.play()
        }
    }

    private func restartEngineLocked(sampleRate: Double, channels: AVAudioChannelCount) {
        player.stop()
        engine.stop()
        engine.reset()
        guard let fmt = AVAudioFormat(standardFormatWithSampleRate: sampleRate, channels: channels) else {
            started = false
            return
        }
        engine.attach(player)
        engine.connect(player, to: engine.mainMixerNode, format: fmt)
        do {
            try engine.start()
            player.play()
            activeFormat = fmt
            queuedBuffers = 0
            started = true
        } catch {
            NSLog("[NNRemote] AVAudioEngine 启动失败: \(error)")
            started = false
        }
    }

    public func stop() {
        lock.lock()
        defer { lock.unlock() }
        if started {
            player.stop()
            engine.stop()
            started = false
            queuedBuffers = 0
        }
    }

    deinit {
        stop()
    }
}
