//! Windows 目标显示器动态 HDR 状态探测（防陈旧工厂）：
//! - 每次探测强制检查 `IDXGIFactory2::IsCurrent()`，失效时重建工厂，避免会话中途开关系统 HDR 返回旧状态；
//! - 通过 `IDXGIOutput6::GetDesc1()` 读取 `DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020` 与最大亮度；
//! - 通过 `DisplayConfigGetDeviceInfo(DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL)` 读取系统 SDR 内容白点（`[80, 1000] nits`）。

use crate::types::WinDisplayHdrState;

#[cfg(windows)]
mod win_impl {
    use super::WinDisplayHdrState;
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::sync::Mutex;
    use windows::Win32::Devices::Display::{
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
        DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
        DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
    };
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory2, IDXGIOutput6};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HMONITOR, MONITORINFOEXW,
        MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
    };
    use windows_core::Interface;

    struct CachedFactory(Option<IDXGIFactory2>);
    // DXGI 工厂对象支持多线程枚举（仅在 Mutex 下受控访问）。
    unsafe impl Send for CachedFactory {}

    static FACTORY: Mutex<CachedFactory> = Mutex::new(CachedFactory(None));

    fn fresh_factory() -> Option<IDXGIFactory2> {
        let mut guard = FACTORY.lock().unwrap_or_else(|e| e.into_inner());
        let valid = guard
            .0
            .as_ref()
            .is_some_and(|f| unsafe { f.IsCurrent().as_bool() });
        if !valid {
            guard.0 = unsafe { CreateDXGIFactory1::<IDXGIFactory2>().ok() };
        }
        guard.0.clone()
    }

    pub fn monitor_for_window(hwnd: Option<u64>) -> HMONITOR {
        unsafe {
            match hwnd {
                Some(raw) if raw != 0 => {
                    let h = MonitorFromWindow(
                        HWND(raw as usize as *mut c_void),
                        MONITOR_DEFAULTTONEAREST,
                    );
                    if !h.is_invalid() {
                        return h;
                    }
                    MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
                }
                _ => MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY),
            }
        }
    }

    fn query_sdr_white_level_for_monitor(hmon: HMONITOR) -> u16 {
        unsafe {
            let mut mi = MONITORINFOEXW::default();
            mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            if !GetMonitorInfoW(hmon, &mut mi.monitorInfo).as_bool() {
                return 203;
            }
            let dev_len = mi
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(mi.szDevice.len());
            let target_device = &mi.szDevice[..dev_len];

            let mut path_count = 0u32;
            let mut mode_count = 0u32;
            if GetDisplayConfigBufferSizes(
                QDC_ONLY_ACTIVE_PATHS,
                &mut path_count,
                &mut mode_count,
            )
            .0 != 0
                || path_count == 0
            {
                return 203;
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
            if QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            )
            .0 != 0
            {
                return 203;
            }
            for path in paths.iter().take(path_count as usize) {
                let mut src_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                    header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                        size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                        adapterId: path.sourceInfo.adapterId,
                        id: path.sourceInfo.id,
                    },
                    ..Default::default()
                };
                if DisplayConfigGetDeviceInfo(&mut src_name.header) != 0 {
                    continue;
                }
                let src_len = src_name
                    .viewGdiDeviceName
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(src_name.viewGdiDeviceName.len());
                if &src_name.viewGdiDeviceName[..src_len] != target_device {
                    continue;
                }
                // Microsoft 规范：GET_SDR_WHITE_LEVEL 必须使用 targetInfo.adapterId 与 targetInfo.id
                let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                    header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                        size: size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                        adapterId: path.targetInfo.adapterId,
                        id: path.targetInfo.id,
                    },
                    SDRWhiteLevel: 0,
                };
                if DisplayConfigGetDeviceInfo(&mut white.header) == 0 && white.SDRWhiteLevel > 0 {
                    let nits = ((u64::from(white.SDRWhiteLevel) * 80) / 1000).clamp(80, 1000);
                    return nits as u16;
                }
            }
            203
        }
    }

    pub fn query_monitor_hdr_state(hmon: HMONITOR) -> WinDisplayHdrState {
        let Some(factory) = fresh_factory() else {
            return WinDisplayHdrState::default();
        };
        let mut a_idx = 0u32;
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(a_idx) } {
            a_idx += 1;
            let mut o_idx = 0u32;
            while let Ok(output) = unsafe { adapter.EnumOutputs(o_idx) } {
                o_idx += 1;
                let Ok(desc) = (unsafe { output.GetDesc() }) else {
                    continue;
                };
                if !desc.AttachedToDesktop.as_bool() || desc.Monitor != hmon {
                    continue;
                }
                if let Ok(output6) = output.cast::<IDXGIOutput6>() {
                    if let Ok(desc1) = unsafe { output6.GetDesc1() } {
                        let hdr_active =
                            desc1.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
                        let max_lum = if desc1.MaxLuminance.is_finite() && desc1.MaxLuminance > 0.0
                        {
                            desc1.MaxLuminance.round().clamp(0.0, 10000.0) as u16
                        } else {
                            0
                        };
                        let sdr_white_nits = if hdr_active {
                            query_sdr_white_level_for_monitor(hmon)
                        } else {
                            203
                        };
                        return WinDisplayHdrState {
                            hdr_active,
                            sdr_white_nits,
                            max_luminance_nits: max_lum,
                        };
                    }
                }
                return WinDisplayHdrState::default();
            }
        }
        WinDisplayHdrState::default()
    }

    pub fn query_target_hdr_state(hwnd: Option<u64>) -> WinDisplayHdrState {
        query_monitor_hdr_state(monitor_for_window(hwnd))
    }
}

#[cfg(windows)]
pub use win_impl::{monitor_for_window, query_monitor_hdr_state, query_target_hdr_state};

#[cfg(not(windows))]
pub fn query_target_hdr_state(_hwnd: Option<u64>) -> WinDisplayHdrState {
    WinDisplayHdrState::default()
}
