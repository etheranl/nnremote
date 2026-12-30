use nn_core::{CaptureSpec, EncodedAccessUnit, FrameKind, VideoCodec, VideoPublisher};
use nn_win_platform::{EncodedPacket, WinCodecKind};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[derive(Default)]
struct State {
    generation: u64,
    first: Option<EncodedAccessUnit>,
    active: bool,
    closed: bool,
    primed: bool,
    dimensions: Option<(u16, u16)>,
    geometry: u64,
    config: u32,
    segment: u64,
    sequence: u64,
}

/// Shadow encoders may prepare one random-access picture before an atomic switch.
/// All calls into this gate come from the producer, never from a QUIC writer.
pub(super) struct CaptureGate {
    spec: CaptureSpec,
    publisher: VideoPublisher,
    state: Mutex<State>,
    changed: Condvar,
}

impl CaptureGate {
    pub(super) fn new(spec: &CaptureSpec, publisher: VideoPublisher) -> Arc<Self> {
        Arc::new(Self {
            spec: spec.clone(),
            publisher,
            state: Mutex::new(State {
                geometry: 1,
                config: 1,
                ..Default::default()
            }),
            changed: Condvar::new(),
        })
    }

    pub(super) fn packet(&self, pkt: EncodedPacket) {
        let mut state = self.state.lock().unwrap();
        while !state.closed && !state.active && state.first.is_some() {
            state = self.changed.wait(state).unwrap();
        }
        if state.closed || pkt.capture_gen < state.generation {
            return;
        }
        state.generation = pkt.capture_gen;
        let codec = match pkt.codec {
            WinCodecKind::H264 => VideoCodec::H264_8Bit,
            WinCodecKind::Hevc => VideoCodec::Hevc8BitMain,
            WinCodecKind::Hevc10BitMain10 => VideoCodec::Hevc10BitMain10,
            WinCodecKind::Hevc8Bit444 => VideoCodec::Hevc8Bit444,
            WinCodecKind::Hevc10Bit444 => VideoCodec::Hevc10Bit444,
        };
        let dims = (pkt.visible_width, pkt.visible_height);
        if codec != self.spec.profile.codec
            || pkt.annex_b.is_empty()
            || pkt.annex_b.len() > nn_core::proto::MAX_VIDEO_FRAME_BYTES
            || dims.0 == 0
            || dims.1 == 0
            || dims.0 > pkt.coded_width
            || dims.1 > pkt.coded_height
            || u32::from(dims.0) > self.spec.profile.max_width
            || u32::from(dims.1) > self.spec.profile.max_height
        {
            drop(state);
            self.invalidate(pkt.capture_gen);
            return;
        }
        if state.dimensions.is_some_and(|old| old != dims) {
            state.geometry += 1;
            state.primed = false;
        }
        state.dimensions = Some(dims);
        if pkt.is_idr {
            state.segment += 1;
            state.primed = true;
        }
        if !state.primed {
            return;
        }
        state.sequence += 1;
        let au = EncodedAccessUnit {
            window_epoch: self.spec.id,
            geometry_epoch: state.geometry,
            codec_config_gen: state.config,
            segment_id: state.segment,
            frame_seq: state.sequence,
            pts_us: pkt.pts_us,
            codec,
            kind: if pkt.is_idr {
                FrameKind::IdrWithConfig
            } else {
                FrameKind::Predicted
            },
            coded_width: pkt.coded_width,
            coded_height: pkt.coded_height,
            visible_width: dims.0,
            visible_height: dims.1,
            payload: pkt.annex_b,
        };
        if state.active {
            self.publish(au);
        } else {
            state.first = Some(au);
            self.changed.notify_all();
        }
    }

    pub(super) fn invalidate(&self, generation: u64) {
        let mut state = self.state.lock().unwrap();
        if state.closed || generation < state.generation {
            return;
        }
        state.generation = generation;
        state.config = state.config.saturating_add(1);
        state.primed = false;
        state.first = None;
        // A bootstrap that already produced a ready IDR must never commit it after invalidation.
        if state.active {
            self.publisher.interrupt(self.spec.id);
        } else if state.sequence > 0 {
            state.closed = true;
        }
        self.changed.notify_all();
    }

    pub(super) fn wait_ready(&self, timeout: Duration) -> bool {
        let (mut state, _) = self
            .changed
            .wait_timeout_while(self.state.lock().unwrap(), timeout, |s| {
                !s.closed && s.first.is_none()
            })
            .unwrap();
        if state.first.is_none() {
            state.closed = true;
        }
        !state.closed
    }

    /// All gates stay locked across validation and the routing swap. No driver work,
    /// networking or waiting for frames takes place inside this transaction.
    pub(super) fn commit_all(
        gates: &[Arc<Self>],
        commit: &mut dyn FnMut() -> nn_core::Result<()>,
    ) -> nn_core::Result<()> {
        let mut states: Vec<_> = gates.iter().map(|g| g.state.lock().unwrap()).collect();
        if states
            .iter()
            .any(|s| s.closed || s.active || s.first.is_none())
        {
            return Err(nn_core::NnError::Transport("准备好的关键帧已失效".into()));
        }
        commit()?;
        for (gate, state) in gates.iter().zip(states.iter_mut()) {
            let first = state.first.take().expect("verified under the same lock");
            gate.publish(first);
            state.active = true;
            gate.changed.notify_all();
        }
        Ok(())
    }

    pub(super) fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        state.first = None;
        self.changed.notify_all();
    }

    fn publish(&self, au: EncodedAccessUnit) {
        nn_core::video_trace::record(
            nn_core::video_trace::Stage::Publish,
            self.spec.id,
            au.segment_id,
            au.frame_seq,
            au.pts_us,
            au.payload.len() as u64,
        );
        self.publisher.send(Arc::new(au));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nn_core::{NegotiatedVideoProfile, ShareScope};

    fn make_gate(id: u64) -> Arc<CaptureGate> {
        CaptureGate::new(
            &CaptureSpec {
                id,
                scope: ShareScope::Display { display_id: 0 },
                instance: None,
                profile: NegotiatedVideoProfile {
                    codec: VideoCodec::H264_8Bit,
                    max_width: 1920,
                    max_height: 1080,
                    max_fps: 60,
                    color_space: nn_core::VideoColorSpace::SdrBt709,
                    sdr_white_nits: 0,
                    max_luminance_nits: 0,
                },
                prefs: Default::default(),
            },
            VideoPublisher::default(),
        )
    }

    fn packet(capture_gen: u64, is_idr: bool) -> EncodedPacket {
        EncodedPacket {
            capture_gen,
            is_idr,
            pts_us: 1,
            codec: WinCodecKind::H264,
            coded_width: 640,
            coded_height: 480,
            visible_width: 640,
            visible_height: 480,
            annex_b: bytes::Bytes::from_static(b"picture"),
        }
    }

    #[test]
    fn invalidated_shadow_aborts_the_whole_transaction() {
        let gates = [make_gate(1), make_gate(2)];
        for gate in &gates {
            gate.packet(packet(1, true));
            assert!(gate.wait_ready(Duration::ZERO));
        }
        gates[1].invalidate(2);
        gates[1].packet(packet(1, true));
        assert!(CaptureGate::commit_all(&gates, &mut || panic!("must not swap")).is_err());
        assert!(!gates[1].wait_ready(Duration::ZERO));
        assert!(!gates[0].state.lock().unwrap().active);
        gates[0].close();
    }

    #[test]
    fn timeout_prevents_late_bootstrap_and_new_generation_needs_new_idr() {
        let timed_out = make_gate(1);
        timed_out.packet(packet(1, false));
        assert!(!timed_out.wait_ready(Duration::ZERO));
        timed_out.packet(packet(1, true));
        assert!(!timed_out.wait_ready(Duration::ZERO));

        let gate = make_gate(2);
        gate.invalidate(2);
        gate.packet(packet(1, true));
        gate.packet(packet(2, false));
        assert!(gate.state.lock().unwrap().first.is_none());
        gate.packet(packet(2, true));
        assert!(gate.wait_ready(Duration::ZERO));
        CaptureGate::commit_all(std::slice::from_ref(&gate), &mut || Ok(())).unwrap();
        gate.invalidate(3);
        gate.packet(packet(2, true));
        gate.packet(packet(3, false));
        assert_eq!(gate.state.lock().unwrap().sequence, 1);
        gate.packet(packet(3, true));
        assert_eq!(gate.state.lock().unwrap().sequence, 2);
        gate.close();
    }
}
