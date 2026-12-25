//! Windows 原生 WASAPI Loopback 系统音频采集与低延迟播放（零虚拟声卡驱动、零 C 工具链）：
//! - 使用 `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY`
//!   交由 Windows 音频引擎直接重采样为 48 kHz 16-bit 双声道交错 PCM；
//! - Host 侧每 20ms（960 帧 = 1920 i16 采样）推送一次给 `nn-core` 进行 IMA-ADPCM + DTX 静音抑制编码；
//! - Controller 侧维护有界播放队列（最多 4 帧 ≈ 80ms），断续网络下自动丢弃过旧缓冲不积累延迟。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};

const TARGET_SAMPLE_RATE: u32 = 48_000;
const TARGET_CHANNELS: u16 = 2;
const TARGET_FRAME_SAMPLES: usize = 960 * 2; // 20ms @ 48kHz stereo

fn make_pcm48_format() -> WAVEFORMATEX {
    let block_align = TARGET_CHANNELS * 2;
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: TARGET_CHANNELS,
        nSamplesPerSec: TARGET_SAMPLE_RATE,
        nAvgBytesPerSec: TARGET_SAMPLE_RATE * u32::from(block_align),
        nBlockAlign: block_align,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

/// Host 侧系统音频回环采集器（无需任何虚拟声卡）。
pub struct WinAudioLoopbackCapture {
    stop_flag: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl WinAudioLoopbackCapture {
    pub fn start<F>(on_pcm: F) -> Self
    where
        F: Fn(u64, u32, u8, Vec<i16>) + Send + Sync + 'static,
    {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop_flag);
        let worker = thread::Builder::new()
            .name("nn-win-wasapi-cap".into())
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let _ = run_loopback_loop(&stop_bg, &on_pcm);
                CoUninitialize();
            })
            .ok();
        Self { stop_flag, worker }
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

impl Drop for WinAudioLoopbackCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

unsafe fn run_loopback_loop<F>(stop: &AtomicBool, on_pcm: &F) -> Result<(), String>
where
    F: Fn(u64, u32, u8, Vec<i16>),
{
    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| format!("MMDeviceEnumerator 失败: {e}"))?;
    let device = enumerator
        .GetDefaultAudioEndpoint(eRender, eConsole)
        .map_err(|e| format!("获取默认播放设备失败: {e}"))?;
    let client: IAudioClient = device
        .Activate(CLSCTX_ALL, None)
        .map_err(|e| format!("激活 IAudioClient 失败: {e}"))?;

    let fmt = make_pcm48_format();
    let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    // 100ms 共享缓冲（100ns 单位 = 1_000_000）
    client
        .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 1_000_000, 0, &fmt, None)
        .map_err(|e| format!("初始化 WASAPI Loopback 失败: {e}"))?;
    let capture: IAudioCaptureClient = client
        .GetService()
        .map_err(|e| format!("获取 IAudioCaptureClient 失败: {e}"))?;
    client
        .Start()
        .map_err(|e| format!("启动 WASAPI Loopback 失败: {e}"))?;

    let started = Instant::now();
    let mut accum: Vec<i16> = Vec::with_capacity(TARGET_FRAME_SAMPLES * 2);

    while !stop.load(Ordering::Acquire) {
        let mut packet_frames = capture.GetNextPacketSize().unwrap_or(0);
        if packet_frames == 0 {
            thread::sleep(Duration::from_millis(8));
            continue;
        }
        while packet_frames > 0 && !stop.load(Ordering::Acquire) {
            let mut data_ptr = std::ptr::null_mut();
            let mut num_frames = 0u32;
            let mut buf_flags = 0u32;
            if capture
                .GetBuffer(&mut data_ptr, &mut num_frames, &mut buf_flags, None, None)
                .is_err()
            {
                break;
            }
            let sample_cnt = (num_frames as usize) * (TARGET_CHANNELS as usize);
            if (buf_flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null() {
                accum.resize(accum.len() + sample_cnt, 0);
            } else {
                let slice = std::slice::from_raw_parts(data_ptr as *const i16, sample_cnt);
                accum.extend_from_slice(slice);
            }
            let _ = capture.ReleaseBuffer(num_frames);

            while accum.len() >= TARGET_FRAME_SAMPLES {
                let chunk: Vec<i16> = accum.drain(..TARGET_FRAME_SAMPLES).collect();
                let pts_us = started.elapsed().as_micros() as u64;
                on_pcm(pts_us, TARGET_SAMPLE_RATE, TARGET_CHANNELS as u8, chunk);
            }
            packet_frames = capture.GetNextPacketSize().unwrap_or(0);
        }
    }
    let _ = client.Stop();
    Ok(())
}

/// Controller 侧 WASAPI 低延迟音频播放器（有界队列防累积延迟）。
pub struct WinAudioPlayer {
    stop_flag: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    queue: Arc<(Mutex<VecDeque<Vec<i16>>>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl Default for WinAudioPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl WinAudioPlayer {
    pub fn new() -> Self {
        Self {
            stop_flag: Arc::new(AtomicBool::new(false)),
            muted: Arc::new(AtomicBool::new(false)),
            queue: Arc::new((Mutex::new(VecDeque::new()), Condvar::new())),
            worker: None,
        }
    }

    pub fn set_muted(&self, is_muted: bool) {
        self.muted.store(is_muted, Ordering::Relaxed);
    }

    pub fn start(&mut self) {
        if self.worker.is_some() {
            return;
        }
        self.stop_flag.store(false, Ordering::Release);
        let stop_bg = Arc::clone(&self.stop_flag);
        let q_bg = Arc::clone(&self.queue);
        self.worker = thread::Builder::new()
            .name("nn-win-wasapi-play".into())
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let _ = run_render_loop(&stop_bg, &q_bg);
                CoUninitialize();
            })
            .ok();
    }

    pub fn enqueue_pcm(&mut self, pcm: Vec<i16>) {
        if self.muted.load(Ordering::Relaxed) || pcm.is_empty() {
            return;
        }
        if self.worker.is_none() {
            self.start();
        }
        let (lock, cv) = &*self.queue;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        while q.len() >= 4 {
            q.pop_front(); // 丢弃过旧包保持 80ms 内低延迟
        }
        q.push_back(pcm);
        cv.notify_one();
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        let (lock, cv) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.clear();
        }
        cv.notify_all();
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

impl Drop for WinAudioPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

unsafe fn run_render_loop(
    stop: &AtomicBool,
    queue: &Arc<(Mutex<VecDeque<Vec<i16>>>, Condvar)>,
) -> Result<(), String> {
    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| format!("MMDeviceEnumerator 失败: {e}"))?;
    let device = enumerator
        .GetDefaultAudioEndpoint(eRender, eConsole)
        .map_err(|e| format!("获取默认播放设备失败: {e}"))?;
    let client: IAudioClient = device
        .Activate(CLSCTX_ALL, None)
        .map_err(|e| format!("激活 IAudioClient 失败: {e}"))?;

    let fmt = make_pcm48_format();
    let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    client
        .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 1_000_000, 0, &fmt, None)
        .map_err(|e| format!("初始化 WASAPI Render 失败: {e}"))?;
    let buf_frames = client
        .GetBufferSize()
        .map_err(|e| format!("GetBufferSize 失败: {e}"))?;
    let render: IAudioRenderClient = client
        .GetService()
        .map_err(|e| format!("获取 IAudioRenderClient 失败: {e}"))?;
    client
        .Start()
        .map_err(|e| format!("启动 WASAPI Render 失败: {e}"))?;

    let (lock, cv) = &**queue;
    while !stop.load(Ordering::Acquire) {
        let pcm_opt = {
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            if q.is_empty() {
                let (g, _) = cv
                    .wait_timeout(q, Duration::from_millis(50))
                    .unwrap_or_else(|e| e.into_inner());
                q = g;
            }
            q.pop_front()
        };
        let Some(pcm) = pcm_opt else {
            continue;
        };
        let mut offset_frames = 0usize;
        let total_frames = pcm.len() / (TARGET_CHANNELS as usize);
        while offset_frames < total_frames && !stop.load(Ordering::Acquire) {
            let padding = client.GetCurrentPadding().unwrap_or(0);
            let avail = buf_frames.saturating_sub(padding) as usize;
            if avail == 0 {
                thread::sleep(Duration::from_millis(4));
                continue;
            }
            let write_frames = avail.min(total_frames - offset_frames);
            if let Ok(dst_ptr) = render.GetBuffer(write_frames as u32) {
                let sample_offset = offset_frames * (TARGET_CHANNELS as usize);
                let sample_len = write_frames * (TARGET_CHANNELS as usize);
                let dst = std::slice::from_raw_parts_mut(dst_ptr as *mut i16, sample_len);
                dst.copy_from_slice(&pcm[sample_offset..sample_offset + sample_len]);
                let _ = render.ReleaseBuffer(write_frames as u32, 0);
                offset_frames += write_frames;
            } else {
                break;
            }
        }
    }
    let _ = client.Stop();
    Ok(())
}
