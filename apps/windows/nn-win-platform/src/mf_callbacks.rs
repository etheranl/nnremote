//! MFT callbacks never take the encoder or a pool lock. Events are drained inside
//! `Invoke` via `EndGetEvent` + immediate re-arm (trampolined for O(1) stack on
//! synchronous re-entry) so back-to-back `HaveOutput` + `NeedInput` never waste an
//! extra thread-scheduling round trip.
use crate::capture_surface::Surface;
use crate::pacing::Ticket;
use crate::video_wake::EncoderWake;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use windows::Win32::Foundation::{E_NOTIMPL, E_POINTER};
use windows::Win32::Media::MediaFoundation::{
    IMFAsyncCallback, IMFAsyncCallback_Impl, IMFAsyncResult, IMFDXGIBuffer, IMFMediaBuffer,
    IMFMediaEvent, IMFMediaEventGenerator, IMFTrackedSample,
};
use windows_core::{Interface, Ref, GUID};

type Input = Arc<Ticket<Arc<Surface>>>;

// COM interfaces obtained in the MF MTA may be transferred across MTA threads.
struct EventInMta(IMFMediaEvent);
unsafe impl Send for EventInMta {}

struct GeneratorInMta(IMFMediaEventGenerator);
unsafe impl Send for GeneratorInMta {}

struct ResultInMta(IMFAsyncResult);
unsafe impl Send for ResultInMta {}

struct CallbackInMta(IMFAsyncCallback);
unsafe impl Send for CallbackInMta {}

struct EventChannel {
    closed: AtomicBool,
    state: Mutex<ChannelState>,
}

#[derive(Default)]
struct ChannelState {
    generator: Option<GeneratorInMta>,
    callback: Option<CallbackInMta>,
    rearming: bool,
    pending_reentry: Option<ResultInMta>,
    events: VecDeque<EventInMta>,
    error: Option<windows_core::Error>,
}

enum Signal {
    Event(Weak<EventChannel>),
    Sample(Input),
    Buffer(Input),
}

#[windows_core::implement(IMFAsyncCallback)]
struct Notify {
    signal: Signal,
    wake: Arc<EncoderWake>,
}

impl Notify {
    fn handle_event(&self, channel: &EventChannel, initial: IMFAsyncResult) {
        let mut current = initial;
        loop {
            let (gen_opt, cb_opt) = {
                let mut st = channel.state.lock().unwrap_or_else(|e| e.into_inner());
                if channel.closed.load(Ordering::Acquire) {
                    return;
                }
                if st.rearming {
                    // Synchronous re-entry from BeginGetEvent on the same thread:
                    // hand off to the outer loop to keep stack depth O(1).
                    st.pending_reentry = Some(ResultInMta(current));
                    return;
                }
                st.rearming = true;
                (
                    st.generator.as_ref().map(|g| GeneratorInMta(g.0.clone())),
                    st.callback.as_ref().map(|c| CallbackInMta(c.0.clone())),
                )
            };

            let Some(gen) = gen_opt else {
                let mut st = channel.state.lock().unwrap_or_else(|e| e.into_inner());
                st.rearming = false;
                return;
            };

            let end_res = unsafe { gen.0.EndGetEvent(&current) };
            let mut next_rearm_ok = false;
            match end_res {
                Ok(event) => {
                    {
                        let mut st = channel.state.lock().unwrap_or_else(|e| e.into_inner());
                        if !channel.closed.load(Ordering::Acquire) {
                            st.events.push_back(EventInMta(event));
                            next_rearm_ok = true;
                        }
                    }
                    self.wake.signal();
                }
                Err(err) => {
                    let mut st = channel.state.lock().unwrap_or_else(|e| e.into_inner());
                    if !channel.closed.load(Ordering::Acquire) {
                        st.error.get_or_insert(err);
                    }
                    self.wake.signal();
                }
            }

            if next_rearm_ok {
                if let Some(cb) = cb_opt {
                    if let Err(err) = unsafe { gen.0.BeginGetEvent(&cb.0, None) } {
                        let mut st = channel.state.lock().unwrap_or_else(|e| e.into_inner());
                        if !channel.closed.load(Ordering::Acquire) {
                            st.error.get_or_insert(err);
                        }
                        self.wake.signal();
                    }
                }
            }

            let mut st = channel.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(reentry) = st.pending_reentry.take() {
                st.rearming = false;
                current = reentry.0;
                continue;
            }
            st.rearming = false;
            return;
        }
    }
}

impl IMFAsyncCallback_Impl for Notify_Impl {
    fn GetParameters(&self, _: *mut u32, _: *mut u32) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Invoke(&self, result: Ref<IMFAsyncResult>) -> windows_core::Result<()> {
        match &self.signal {
            Signal::Event(channel) => {
                let Some(channel) = channel.upgrade() else {
                    return Ok(());
                };
                let Some(value) = result.as_ref() else {
                    return Err(E_POINTER.into());
                };
                self.handle_event(&channel, value.clone());
                return Ok(());
            }
            Signal::Sample(ticket) => ticket.sample_returned(),
            Signal::Buffer(_) => return Ok(()),
        }
        self.wake.signal();
        Ok(())
    }
}

impl Drop for Notify {
    fn drop(&mut self) {
        if let Signal::Buffer(ticket) = &self.signal {
            ticket.buffer_returned();
            self.wake.signal();
        }
    }
}

pub(super) struct Events {
    channel: Arc<EventChannel>,
}

impl Drop for Events {
    fn drop(&mut self) {
        self.channel.closed.store(true, Ordering::Release);
        let mut st = self.channel.state.lock().unwrap_or_else(|e| e.into_inner());
        st.generator = None;
        st.callback = None;
        st.pending_reentry = None;
        st.events.clear();
    }
}

impl Events {
    pub(super) fn begin(
        events: &IMFMediaEventGenerator,
        wake: Arc<EncoderWake>,
    ) -> windows_core::Result<Self> {
        let channel = Arc::new(EventChannel {
            closed: AtomicBool::new(false),
            state: Mutex::new(ChannelState {
                generator: Some(GeneratorInMta(events.clone())),
                ..Default::default()
            }),
        });
        let callback: IMFAsyncCallback = Notify {
            signal: Signal::Event(Arc::downgrade(&channel)),
            wake,
        }
        .into();
        {
            let mut st = channel.state.lock().unwrap_or_else(|e| e.into_inner());
            st.callback = Some(CallbackInMta(callback.clone()));
        }
        let guard = Self { channel };
        unsafe {
            events.BeginGetEvent(&callback, None)?;
        }
        Ok(guard)
    }

    pub(super) fn take(
        &self,
        _events: &IMFMediaEventGenerator,
    ) -> windows_core::Result<Option<IMFMediaEvent>> {
        let mut st = self.channel.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(event) = st.events.pop_front() {
            return Ok(Some(event.0));
        }
        if let Some(err) = st.error.take() {
            return Err(err);
        }
        Ok(None)
    }
}

pub(super) fn track(
    sample: &IMFTrackedSample,
    buffer: &IMFMediaBuffer,
    ticket: Input,
    wake: &Arc<EncoderWake>,
) -> windows_core::Result<()> {
    // Hold a distinct sentinel until the buffer (which can be retained separately) dies.
    const RETURN_TOKEN: GUID = GUID::from_u128(0x841b374f_921e_43d4_b399_4a5752b20aa7);
    let owner: IMFAsyncCallback = Notify {
        signal: Signal::Buffer(ticket.clone()),
        wake: wake.clone(),
    }
    .into();
    let release: IMFAsyncCallback = Notify {
        signal: Signal::Sample(ticket),
        wake: wake.clone(),
    }
    .into();
    unsafe {
        buffer
            .cast::<IMFDXGIBuffer>()?
            .SetUnknown(&RETURN_TOKEN, &owner)?;
        sample.SetAllocator(&release, None)
    }
}
