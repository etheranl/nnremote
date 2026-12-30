//! Per-pipeline Win32 wait objects. No process-wide timer changes and no spin loops.
use std::time::Instant;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CreateEventW, CreateWaitableTimerExW, SetEvent, SetWaitableTimer, WaitForMultipleObjects,
    WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
};

struct Owned(HANDLE);
// Kernel events and timers may be signalled from any thread. Last owner closes them.
unsafe impl Send for Owned {}
unsafe impl Sync for Owned {}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub(crate) struct Event(Owned);
impl Event {
    pub(crate) fn new() -> Result<Self, String> {
        unsafe { CreateEventW(None, false, false, None) }
            .map(|h| Self(Owned(h)))
            .map_err(|e| format!("创建视频事件失败: {e}"))
    }
    pub(crate) fn handle(&self) -> HANDLE {
        self.0 .0
    }
    pub(crate) fn signal(&self) {
        unsafe {
            let _ = SetEvent(self.handle());
        }
    }
    pub(crate) fn wait_ms(&self, ms: u32) -> bool {
        unsafe { WaitForSingleObject(self.handle(), ms) == WAIT_OBJECT_0 }
    }
}

/// One waiter. Durable state is inspected before each wait, so coalescing signals is safe.
pub(crate) struct EncoderWake {
    event: Event,
    timer: Option<Owned>,
    pub(crate) high_resolution: bool,
}

impl EncoderWake {
    pub(crate) fn new() -> Result<Self, String> {
        let event = Event::new()?;
        let timer = |flags| {
            unsafe { CreateWaitableTimerExW(None, None, flags, TIMER_ALL_ACCESS.0) }
                .ok()
                .map(Owned)
        };
        let high = timer(CREATE_WAITABLE_TIMER_HIGH_RESOLUTION);
        Ok(Self {
            event,
            high_resolution: high.is_some(),
            timer: high.or_else(|| timer(0)),
        })
    }
    pub(crate) fn signal(&self) {
        self.event.signal();
    }
    pub(crate) fn wait(&self, until: Option<Instant>) {
        let Some(deadline) = until else {
            self.event.wait_ms(INFINITE);
            return;
        };
        let t = deadline.saturating_duration_since(Instant::now());
        if t.is_zero() {
            return;
        }
        if let Some(timer) = &self.timer {
            let ticks = -(t.as_nanos().div_ceil(100).min(i64::MAX as u128) as i64);
            unsafe {
                if SetWaitableTimer(timer.0, &ticks, 0, None, None, false).is_ok() {
                    let events = [self.event.handle(), timer.0];
                    let result = WaitForMultipleObjects(&events, false, INFINITE);
                    if result.0 <= 1 {
                        return;
                    }
                }
            }
        }
        self.event
            .wait_ms(t.as_nanos().div_ceil(1_000_000).min(u32::MAX as u128 - 1) as u32);
    }
}
