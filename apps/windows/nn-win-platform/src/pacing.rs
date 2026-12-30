//! The wall clock never sets PTS. One clock per capture generation, one ledger per MFT.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const NS: u128 = 1_000_000_000;
pub(crate) const MAX_INFLIGHT: usize = 4;
pub(crate) const WATCHDOG: Duration = Duration::from_millis(900);

/// Deadlines are absolute. A late wake selects one input, never a catch-up burst.
pub(crate) struct Cadence {
    fps: u128,
    start: Option<Instant>,
    beat: u128,
}

impl Cadence {
    pub(crate) fn new(fps: u32) -> Self {
        Self {
            fps: fps.max(1) as u128,
            start: None,
            beat: 0,
        }
    }

    pub(crate) fn due(&self, now: Instant) -> Instant {
        self.start.map_or(now, |start| {
            start + Duration::from_nanos((self.beat * NS).div_ceil(self.fps) as u64)
        })
    }

    // Time without pending content is not a scheduling delay. Advancing the absolute
    // clock through an idle desktop must not inflate the busy-path stall counters.
    // Guard against micro-bursts (< 25% of one frame period) without creating a 50%
    // midpoint cliff for 48 Hz or 144 Hz 3:2 pulldown sources.
    pub(crate) fn submitted(&mut self, now: Instant, pending_since: Instant) -> (Duration, u64) {
        let due = self.due(now);
        let late = now.saturating_duration_since(due.max(pending_since));
        let start = *self.start.get_or_insert(now);
        let next_beat = |at: Instant| {
            let elapsed = at.saturating_duration_since(start).as_nanos();
            (elapsed * 4 * self.fps + NS).div_ceil(4 * NS)
        };
        let earliest = next_beat(pending_since).max(self.beat + 1);
        self.beat = next_beat(now).max(self.beat + 1);
        (late, self.beat.saturating_sub(earliest) as u64)
    }
}

pub(crate) fn next_pts(candidate: u64, previous: u64) -> u64 {
    candidate.max(previous.saturating_add(1))
}

/// A callback retains only its original ticket. It cannot credit a restarted encoder.
/// The DXGI buffer can outlive the tracked sample and vice versa.
pub(crate) struct Ticket<T> {
    pub(crate) surface: Option<T>,
    sample_returned: AtomicBool,
    buffer_returned: AtomicBool,
}

impl<T> Ticket<T> {
    pub(crate) fn new(surface: Option<T>) -> Arc<Self> {
        let independent = surface.is_none();
        Arc::new(Self {
            surface,
            sample_returned: AtomicBool::new(independent),
            buffer_returned: AtomicBool::new(independent),
        })
    }

    pub(crate) fn sample_returned(&self) {
        self.sample_returned.store(true, Ordering::Release);
    }

    pub(crate) fn buffer_returned(&self) {
        self.buffer_returned.store(true, Ordering::Release);
    }

    fn returned(&self) -> bool {
        self.sample_returned.load(Ordering::Acquire) && self.buffer_returned.load(Ordering::Acquire)
    }
}

struct Pending<T> {
    pts: u64,
    expires: Instant,
    picture: bool,
    ticket: Arc<Ticket<T>>,
}

pub(crate) struct InFlight<T>(Vec<Pending<T>>);

impl<T> Default for InFlight<T> {
    fn default() -> Self {
        Self(Vec::with_capacity(MAX_INFLIGHT))
    }
}

impl<T> InFlight<T> {
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn has_space(&self) -> bool {
        self.len() < MAX_INFLIGHT
    }

    pub(crate) fn submit(
        &mut self,
        now: Instant,
        pts: u64,
        ticket: Arc<Ticket<T>>,
    ) -> Result<(), String> {
        if !self.has_space() || self.0.iter().any(|p| p.pts == pts) {
            return Err("编码器在途输入已满或时间戳重复".into());
        }
        self.0.push(Pending {
            pts,
            expires: now + WATCHDOG,
            picture: false,
            ticket,
        });
        Ok(())
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.0.first().map(|p| p.expires)
    }

    /// Only called for a complete access unit with a VCL NAL. No FIFO inference.
    pub(crate) fn picture(&mut self, pts: u64) -> Result<(), String> {
        let p = self
            .0
            .iter_mut()
            .find(|p| p.pts == pts && !p.picture)
            .ok_or("编码器输出时间戳无法与输入关联")?;
        p.picture = true;
        Ok(())
    }

    pub(crate) fn has_reapable(&self) -> bool {
        self.0.iter().any(|p| p.picture && p.ticket.returned())
    }

    pub(crate) fn reap(
        &mut self,
        mut fence: impl FnMut(&T) -> Result<bool, String>,
    ) -> Result<(), String> {
        let mut index = 0;
        while index < self.0.len() {
            let p = &self.0[index];
            if p.picture && p.ticket.returned() {
                let complete = match p.ticket.surface.as_ref() {
                    Some(surface) => fence(surface)?,
                    None => true,
                };
                if complete {
                    self.0.remove(index);
                    continue;
                }
            }
            index += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_at(target_fps: u32, source: u32) -> Vec<u32> {
        let start = Instant::now();
        let mut cadence = Cadence::new(target_fps);
        let mut pending = None;
        let mut index = 0;
        let mut selected = vec![];
        let end = start + Duration::from_secs(10);
        let mut now = start;
        while now < end {
            let arrival = start
                + Duration::from_nanos(
                    (u64::from(index) * 1_000_000_000).div_ceil(u64::from(source)),
                );
            now = if pending.is_some() {
                arrival.min(cadence.due(now))
            } else {
                arrival
            };
            if now >= end {
                break;
            }
            if now == arrival {
                pending = Some(index);
                index += 1;
            }
            if cadence.due(now) <= now {
                selected.push(pending.take().unwrap());
                cadence.submitted(now, now);
            }
        }
        selected
    }

    fn run(source: u32) -> Vec<u32> {
        run_at(60, source)
    }

    #[test]
    fn rational_clock_limits_144_hz_and_never_pads_slow_sources() {
        for (fps, expected) in [(144, 600), (60, 600), (30, 300), (24, 240)] {
            let frames = run(fps);
            assert_eq!(frames.len(), expected);
            assert!(frames.windows(2).all(|p| p[0] < p[1]));
        }
        // 120 Hz / 144 Hz 档位验证：60 fps 片源在 144 Hz 档自然保持 60 fps 零空转
        assert_eq!(run_at(120, 120).len(), 1200);
        assert_eq!(run_at(120, 60).len(), 600);
        assert_eq!(run_at(144, 144).len(), 1440);
        assert_eq!(run_at(144, 60).len(), 600);
    }

    #[test]
    fn preserve_last_input_and_skip_catch_up_after_a_stall() {
        let origin = Instant::now();
        let mut c = Cadence::new(60);
        assert_eq!(c.due(origin), origin);
        c.submitted(origin, origin);
        let early = origin + Duration::from_millis(5);
        let tail = c.due(early);
        assert_eq!(tail - origin, Duration::from_nanos(16_666_667));
        c.submitted(tail, early);
        let delayed = origin + Duration::from_millis(98);
        assert_eq!(c.submitted(delayed, tail).1, 4);
        assert_eq!(c.due(delayed) - origin, Duration::from_nanos(116_666_667));
        assert_eq!(next_pts(1, 100), 101);
        assert_eq!(next_pts(250, 100), 250);
    }

    #[test]
    fn idle_time_and_slow_sources_do_not_count_as_busy_skips() {
        let start = Instant::now();
        let mut c = Cadence::new(60);
        c.submitted(start, start);
        for ms in [42, 84, 126, 32_000] {
            let arrival = start + Duration::from_millis(ms);
            assert_eq!(c.submitted(arrival, arrival), (Duration::ZERO, 0));
            assert!(c.due(arrival) > arrival);
        }
        let pending = start + Duration::from_millis(32_003);
        let (delay, missed) = c.submitted(start + Duration::from_millis(32_060), pending);
        assert_eq!(delay, Duration::from_nanos(43_333_333));
        assert_eq!(missed, 2);
    }

    #[test]
    fn no_midpoint_cliff_for_144hz_pulldown_or_48hz_with_jitter() {
        // 60 fps video on a 144 Hz display updates in 2-3-2-3-2 refresh pulldown
        // (13.89 ms / 20.83 ms). Even with 8.5 ms processing before submit,
        // the 25% guard must not halve the frame rate.
        let origin = Instant::now();
        let mut c = Cadence::new(60);
        let mut emitted = 0usize;
        let mut idx = 0usize;
        let arrivals: Vec<Instant> = (0..600)
            .map(|k| {
                let refreshes = ((k as u64) * 144).div_ceil(60);
                origin + Duration::from_nanos((refreshes * 1_000_000_000).div_ceil(144))
            })
            .collect();
        let mut pending: Option<Instant> = None;
        let mut now = origin;
        while idx < arrivals.len() || pending.is_some() {
            let next_arrival = arrivals.get(idx).copied();
            let can_send = pending.map(|_| c.due(now).max(now));
            match (next_arrival, can_send) {
                (Some(arr), Some(send)) if arr <= send => {
                    now = arr;
                    pending = Some(arr);
                    idx += 1;
                }
                (Some(arr), None) => {
                    now = arr;
                    pending = Some(arr);
                    idx += 1;
                }
                (_, Some(send)) => {
                    let p = pending.take().unwrap();
                    now = send;
                    // Using pick_time (`send`) before conversion keeps beat cadence rock-solid.
                    c.submitted(send, p);
                    emitted += 1;
                    now += Duration::from_micros(8_500);
                }
                (None, None) => break,
            }
        }
        assert_eq!(emitted, 600);
    }

    #[test]
    fn require_picture_and_both_owners_and_gpu_in_any_order() {
        let now = Instant::now();
        let mut active = InFlight::default();
        let first = Ticket::new(Some(1));
        let other = Ticket::new(Some(2));
        let third = Ticket::new(Some(3));
        let fourth = Ticket::new(Some(4));
        active.submit(now, 1, first.clone()).unwrap();
        active.submit(now, 2, other.clone()).unwrap();
        active.submit(now, 3, third.clone()).unwrap();
        active.submit(now, 4, fourth.clone()).unwrap();
        assert_eq!(active.deadline(), Some(now + WATCHDOG));
        assert!(active.submit(now, 5, Ticket::new(None)).is_err());
        first.sample_returned();
        first.buffer_returned();
        active.picture(2).unwrap();
        other.buffer_returned();
        active.reap(|_| panic!("premature reuse")).unwrap();
        assert!(!active.has_space());
        assert!(!active.has_reapable());
        assert!(active.picture(2).is_err());
        assert!(active.picture(5).is_err());
        other.sample_returned();
        assert!(active.has_reapable());
        // Non-blocking GPU fence returning false must retain the slot without blocking.
        active.reap(|_| Ok(false)).unwrap();
        assert!(!active.has_space());
        assert!(active.reap(|_| Err("GPU lost".into())).is_err());
        assert!(!active.has_space());
        let mut freed = vec![];
        active
            .reap(|v| {
                freed.push(*v);
                Ok(true)
            })
            .unwrap();
        assert_eq!(freed, [2]);
        assert!(active.has_space());
        active.picture(1).unwrap();
        active.picture(3).unwrap();
        active.picture(4).unwrap();
        third.sample_returned();
        third.buffer_returned();
        fourth.sample_returned();
        fourth.buffer_returned();
        active
            .reap(|v| {
                freed.push(*v);
                Ok(true)
            })
            .unwrap();
        assert_eq!(freed, [2, 1, 3, 4]);
        assert_eq!(active.deadline(), None);
    }

    #[test]
    fn late_callback_cannot_retire_a_new_generation() {
        let old = Ticket::new(Some(1));
        let mut next = InFlight::default();
        next.submit(Instant::now(), 10, Ticket::new(Some(2)))
            .unwrap();
        next.picture(10).unwrap();
        old.sample_returned();
        old.buffer_returned();
        next.reap(|_| panic!("old callback")).unwrap();
        assert!(next.deadline().is_some());
    }
}
