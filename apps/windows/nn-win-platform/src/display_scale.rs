//! Windows 显示器 DPI 缩放查询与实时切换模块（无需注销/重启，与“Windows 设置 → 显示 → 缩放”同一套 CCD API）：
//! - 使用 `GetDisplayConfigBufferSizes` / `QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS)` 枚举活动显示器，
//!   自动将主显示器（`position == (0, 0)`）排在 `display_index = 0`；
//! - 使用 `DisplayConfigGetDeviceInfo(-3)` 读取该显示器当前缩放、系统推荐缩放及支持的全部档位
//!   （如 `100% / 125% / 150% / 175% / 200% / 225% / 250% / 300%`）；
//! - 使用 `DisplayConfigSetDeviceInfo(-4)` 即时应用新缩放倍率，并立即复读校验生效值。

use crate::types::{WinDisplayMode, WinDisplayModesView, WinDisplayScaleView};

/// Windows 系统标准 DPI 缩放档位表（索引 0 对应 `min_scale_rel`，即 100%）。
pub const WINDOWS_DPI_SCALES: [u32; 12] = [
    100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500,
];

/// 在显示器可用分辨率列表中挑选最匹配 `(target_w, target_h)` 的档位（优先精确命中，其次同宽高比与最小像素差）。
pub fn pick_best_mode(
    modes: &[WinDisplayMode],
    target_w: u32,
    target_h: u32,
    prefer_refresh_hz: u32,
) -> Option<WinDisplayMode> {
    if modes.is_empty() || target_w == 0 || target_h == 0 {
        return None;
    }
    let target_aspect = (target_w as f64) / (target_h as f64);
    let target_area = (target_w as f64) * (target_h as f64);

    let exact: Vec<WinDisplayMode> = modes
        .iter()
        .copied()
        .filter(|m| m.width == target_w && m.height == target_h)
        .collect();
    if !exact.is_empty() {
        return exact.into_iter().max_by_key(|m| {
            let hz_ok = prefer_refresh_hz > 0 && m.refresh_hz >= prefer_refresh_hz;
            (hz_ok, m.refresh_hz)
        });
    }

    modes.iter().copied().min_by(|a, b| {
        let score = |m: &WinDisplayMode| -> (u8, i64, i64) {
            let aspect = (m.width as f64) / (m.height.max(1) as f64);
            let aspect_diff = ((aspect - target_aspect).abs() / target_aspect).max(0.0);
            let bucket = if aspect_diff <= 0.04 {
                0
            } else if aspect_diff <= 0.12 {
                1
            } else {
                2
            };
            let dw = (m.width as i64 - target_w as i64).abs();
            let dh = (m.height as i64 - target_h as i64).abs();
            let area_diff = (((m.width as f64) * (m.height as f64)) - target_area).abs() as i64;
            let dist = (dw + dh) * 1000 + area_diff / 4096;
            let hz_pen = if prefer_refresh_hz > 0 && m.refresh_hz >= prefer_refresh_hz {
                0
            } else {
                -(m.refresh_hz as i64)
            };
            (bucket, dist, hz_pen)
        };
        score(a).cmp(&score(b))
    })
}

/// 将 Windows CCD 返回的相对缩放索引 `(min_rel, cur_rel, max_rel)` 换算为百分比 `(当前值, 推荐值, 支持档位表)`。
pub fn decode_relative_dpi(min_rel: i32, cur_rel: i32, max_rel: i32) -> (u32, u32, Vec<u32>) {
    let max_valid = (WINDOWS_DPI_SCALES.len() - 1) as i32;
    let rec_idx = (-min_rel).clamp(0, max_valid) as usize;
    let cur_idx = (cur_rel - min_rel).clamp(0, max_valid) as usize;
    let max_idx = (max_rel - min_rel).clamp(0, max_valid) as usize;
    let supported = WINDOWS_DPI_SCALES[0..=max_idx].to_vec();
    (
        WINDOWS_DPI_SCALES[cur_idx],
        WINDOWS_DPI_SCALES[rec_idx],
        supported,
    )
}

/// 将目标缩放百分比（如 125 / 150 / 175）换算为 `DisplayConfigSetDeviceInfo(-4)` 所需的相对索引 `scale_rel`。
pub fn encode_relative_dpi(min_rel: i32, max_rel: i32, target_pct: u32) -> Result<i32, String> {
    let Some(idx) = WINDOWS_DPI_SCALES.iter().position(|&v| v == target_pct) else {
        return Err(format!("不支持的 Windows 缩放倍率: {target_pct}%"));
    };
    let max_valid = (WINDOWS_DPI_SCALES.len() - 1) as i32;
    let max_idx = (max_rel - min_rel).clamp(0, max_valid) as usize;
    if idx > max_idx {
        return Err(format!(
            "当前显示器最高仅支持 {}%，无法设置为 {target_pct}%",
            WINDOWS_DPI_SCALES[max_idx]
        ));
    }
    Ok((idx as i32) + min_rel)
}

#[cfg(windows)]
mod win_impl {
    use std::collections::HashMap;
    use std::mem::size_of;
    use std::sync::{Mutex, OnceLock};

    use windows::Win32::Devices::Display::{
        DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo, GetDisplayConfigBufferSizes,
        QueryDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_DEVICE_INFO_TYPE,
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO,
        QDC_ONLY_ACTIVE_PATHS,
    };
    use windows::Win32::Foundation::LUID;
    use windows::Win32::Graphics::Gdi::{
        ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsExW, CDS_TYPE, DEVMODEW,
        DISPLAY_DEVICEW, DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICE_PRIMARY_DEVICE,
        DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH,
        ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_FLAGS, ENUM_DISPLAY_SETTINGS_MODE,
    };
    use windows_core::PCWSTR;

    use super::{
        decode_relative_dpi, encode_relative_dpi, pick_best_mode, WinDisplayMode,
        WinDisplayModesView, WinDisplayScaleView,
    };

    struct SavedDisplayState {
        device_name: [u16; 32],
        original_dm: DEVMODEW,
        original_scale_pct: Option<u32>,
    }

    fn saved_displays() -> &'static Mutex<HashMap<u32, SavedDisplayState>> {
        static CELL: OnceLock<Mutex<HashMap<u32, SavedDisplayState>>> = OnceLock::new();
        CELL.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn enumerate_display_devices() -> Vec<[u16; 32]> {
        unsafe {
            let mut list: Vec<(bool, u32, [u16; 32])> = Vec::new();
            let mut idx = 0u32;
            loop {
                let mut dd = DISPLAY_DEVICEW {
                    cb: size_of::<DISPLAY_DEVICEW>() as u32,
                    ..Default::default()
                };
                if !EnumDisplayDevicesW(PCWSTR::null(), idx, &mut dd, 0).as_bool() {
                    break;
                }
                idx += 1;
                if dd.StateFlags.contains(DISPLAY_DEVICE_ACTIVE) {
                    let is_primary = dd.StateFlags.contains(DISPLAY_DEVICE_PRIMARY_DEVICE);
                    list.push((!is_primary, idx, dd.DeviceName));
                }
            }
            list.sort_by_key(|(not_primary, order, _)| (*not_primary, *order));
            list.into_iter().map(|(_, _, name)| name).collect()
        }
    }

    fn current_devmode(device_name: &[u16; 32]) -> Option<DEVMODEW> {
        unsafe {
            let mut dm = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            if EnumDisplaySettingsExW(
                PCWSTR(device_name.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut dm,
                ENUM_DISPLAY_SETTINGS_FLAGS(0),
            )
            .as_bool()
            {
                Some(dm)
            } else {
                None
            }
        }
    }

    pub fn primary_screen_resolution() -> (u32, u32) {
        let devs = enumerate_display_devices();
        if let Some(dev) = devs.first() {
            if let Some(dm) = current_devmode(dev) {
                if dm.dmPelsWidth >= 800 && dm.dmPelsHeight >= 600 {
                    return (dm.dmPelsWidth, dm.dmPelsHeight);
                }
            }
        }
        (1920, 1080)
    }

    pub fn get_display_modes(display_index: u32) -> WinDisplayModesView {
        let devs = enumerate_display_devices();
        let Some(dev) = devs.get(display_index as usize) else {
            return WinDisplayModesView {
                display_index,
                supported: false,
                ..Default::default()
            };
        };
        let Some(cur) = current_devmode(dev) else {
            return WinDisplayModesView {
                display_index,
                supported: false,
                ..Default::default()
            };
        };

        let mut best_by_wh: HashMap<(u32, u32), u32> = HashMap::new();
        unsafe {
            let mut mode_idx = 0u32;
            loop {
                let mut dm = DEVMODEW {
                    dmSize: size_of::<DEVMODEW>() as u16,
                    ..Default::default()
                };
                if !EnumDisplaySettingsExW(
                    PCWSTR(dev.as_ptr()),
                    ENUM_DISPLAY_SETTINGS_MODE(mode_idx),
                    &mut dm,
                    ENUM_DISPLAY_SETTINGS_FLAGS(0),
                )
                .as_bool()
                {
                    break;
                }
                mode_idx += 1;
                if dm.dmBitsPerPel == 32 && dm.dmPelsWidth >= 800 && dm.dmPelsHeight >= 600 {
                    let entry = best_by_wh
                        .entry((dm.dmPelsWidth, dm.dmPelsHeight))
                        .or_insert(0);
                    if dm.dmDisplayFrequency > *entry {
                        *entry = dm.dmDisplayFrequency;
                    }
                }
            }
        }

        let mut modes: Vec<WinDisplayMode> = best_by_wh
            .into_iter()
            .map(|((width, height), refresh_hz)| WinDisplayMode {
                width,
                height,
                refresh_hz,
            })
            .collect();
        modes.sort_by(|a, b| {
            let aa = (a.width as u64) * (a.height as u64);
            let ba = (b.width as u64) * (b.height as u64);
            ba.cmp(&aa).then_with(|| b.width.cmp(&a.width))
        });

        let (native_width, native_height) = saved_displays()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&display_index)
            .map(|s| (s.original_dm.dmPelsWidth, s.original_dm.dmPelsHeight))
            .unwrap_or((cur.dmPelsWidth, cur.dmPelsHeight));

        WinDisplayModesView {
            display_index,
            supported: !modes.is_empty(),
            current_width: cur.dmPelsWidth,
            current_height: cur.dmPelsHeight,
            current_refresh_hz: cur.dmDisplayFrequency,
            native_width,
            native_height,
            modes,
        }
    }

    pub fn set_display_mode(
        display_index: u32,
        width: u32,
        height: u32,
        refresh_hz: u32,
        restore_on_disconnect: bool,
    ) -> Result<WinDisplayModesView, String> {
        if width == 0 && height == 0 {
            restore_display(display_index);
            return Ok(get_display_modes(display_index));
        }

        let devs = enumerate_display_devices();
        let Some(dev) = devs.get(display_index as usize) else {
            return Err(format!("未找到索引为 {display_index} 的活动 Windows 显示器"));
        };
        let cur = current_devmode(dev).ok_or_else(|| "无法读取当前显示器分辨率".to_string())?;
        let snap = get_display_modes(display_index);
        let Some(target) = pick_best_mode(&snap.modes, width, height, refresh_hz) else {
            return Err(format!("当前显示器无匹配分辨率 ({width}x{height})"));
        };

        if restore_on_disconnect {
            let mut guard = saved_displays().lock().unwrap_or_else(|e| e.into_inner());
            guard.entry(display_index).or_insert_with(|| {
                let scale_view = get_display_scale(display_index);
                SavedDisplayState {
                    device_name: *dev,
                    original_dm: cur,
                    original_scale_pct: if scale_view.supported {
                        Some(scale_view.current_scale_pct)
                    } else {
                        None
                    },
                }
            });
        }

        let mut next_dm = cur;
        next_dm.dmPelsWidth = target.width;
        next_dm.dmPelsHeight = target.height;
        next_dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT;
        if target.refresh_hz > 0 {
            next_dm.dmDisplayFrequency = target.refresh_hz;
            next_dm.dmFields |= DM_DISPLAYFREQUENCY;
        }

        // 不带 CDS_UPDATEREGISTRY，确保仅会话期临时生效，绝不污染系统永久配置
        let res = unsafe {
            ChangeDisplaySettingsExW(
                PCWSTR(dev.as_ptr()),
                Some(&next_dm),
                None,
                CDS_TYPE(0),
                None,
            )
        };
        if res != DISP_CHANGE_SUCCESSFUL {
            return Err(format!(
                "ChangeDisplaySettingsExW 切换 {}x{} 失败 (code={})",
                target.width, target.height, res.0
            ));
        }
        Ok(get_display_modes(display_index))
    }

    pub fn restore_display(display_index: u32) {
        let saved = saved_displays()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&display_index);
        if let Some(st) = saved {
            unsafe {
                let _ = ChangeDisplaySettingsExW(
                    PCWSTR(st.device_name.as_ptr()),
                    Some(&st.original_dm),
                    None,
                    CDS_TYPE(0),
                    None,
                );
            }
            if let Some(orig_scale) = st.original_scale_pct {
                let _ = set_display_scale(display_index, orig_scale);
            }
        }
    }

    pub fn restore_all_displays() {
        let keys: Vec<u32> = saved_displays()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .copied()
            .collect();
        for idx in keys {
            restore_display(idx);
        }
    }

    const DISPLAYCONFIG_DEVICE_INFO_GET_DPI_SCALE: i32 = -3;
    const DISPLAYCONFIG_DEVICE_INFO_SET_DPI_SCALE: i32 = -4;

    #[repr(C)]
    struct DisplayConfigGetDpiScale {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
        min_scale_rel: i32,
        cur_scale_rel: i32,
        max_scale_rel: i32,
    }

    #[repr(C)]
    struct DisplayConfigSetDpiScale {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
        scale_rel: i32,
    }

    #[derive(Clone, Copy)]
    struct ActiveDisplaySource {
        adapter_id: LUID,
        source_id: u32,
        pos_x: i32,
        pos_y: i32,
    }

    fn enumerate_active_sources() -> Vec<ActiveDisplaySource> {
        unsafe {
            let mut path_count: u32 = 0;
            let mut mode_count: u32 = 0;
            if GetDisplayConfigBufferSizes(
                QDC_ONLY_ACTIVE_PATHS,
                &mut path_count,
                &mut mode_count,
            )
            .0 != 0
                || path_count == 0
            {
                return Vec::new();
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
                return Vec::new();
            }
            paths.truncate(path_count as usize);
            modes.truncate(mode_count as usize);

            let mut list: Vec<ActiveDisplaySource> = Vec::new();
            for p in &paths {
                let adapter_id = p.sourceInfo.adapterId;
                let source_id = p.sourceInfo.id;
                if list.iter().any(|s| {
                    s.adapter_id.LowPart == adapter_id.LowPart
                        && s.adapter_id.HighPart == adapter_id.HighPart
                        && s.source_id == source_id
                }) {
                    continue;
                }
                let mode_idx = p.sourceInfo.Anonymous.modeInfoIdx as usize;
                let (pos_x, pos_y) = modes
                    .get(mode_idx)
                    .filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE)
                    .map(|m| {
                        let pos = m.Anonymous.sourceMode.position;
                        (pos.x, pos.y)
                    })
                    .unwrap_or((i32::MAX, i32::MAX));

                list.push(ActiveDisplaySource {
                    adapter_id,
                    source_id,
                    pos_x,
                    pos_y,
                });
            }

            // 主显示器 (0, 0) 始终排在 index 0，其余按从左到右、从上到下稳定排序
            list.sort_by_key(|s| {
                let is_primary = !(s.pos_x == 0 && s.pos_y == 0);
                (is_primary, s.pos_x, s.pos_y, s.source_id)
            });
            list
        }
    }

    fn query_raw_dpi(src: ActiveDisplaySource) -> Result<DisplayConfigGetDpiScale, String> {
        let mut req = DisplayConfigGetDpiScale {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(DISPLAYCONFIG_DEVICE_INFO_GET_DPI_SCALE),
                size: size_of::<DisplayConfigGetDpiScale>() as u32,
                adapterId: src.adapter_id,
                id: src.source_id,
            },
            min_scale_rel: 0,
            cur_scale_rel: 0,
            max_scale_rel: 0,
        };
        let status = unsafe { DisplayConfigGetDeviceInfo(&mut req.header) };
        if status != 0 {
            return Err(format!("DisplayConfigGetDeviceInfo 返回错误码 {status}"));
        }
        Ok(req)
    }

    pub fn get_display_scale(display_index: u32) -> WinDisplayScaleView {
        let sources = enumerate_active_sources();
        let Some(&src) = sources.get(display_index as usize) else {
            return WinDisplayScaleView {
                display_index,
                supported: false,
                ..Default::default()
            };
        };
        let Ok(raw) = query_raw_dpi(src) else {
            return WinDisplayScaleView {
                display_index,
                supported: false,
                ..Default::default()
            };
        };
        let (current_scale_pct, recommended_scale_pct, supported_scales_pct) =
            decode_relative_dpi(raw.min_scale_rel, raw.cur_scale_rel, raw.max_scale_rel);
        WinDisplayScaleView {
            display_index,
            supported: true,
            current_scale_pct,
            recommended_scale_pct,
            supported_scales_pct,
        }
    }

    pub fn set_display_scale(
        display_index: u32,
        target_pct: u32,
    ) -> Result<WinDisplayScaleView, String> {
        let sources = enumerate_active_sources();
        let Some(&src) = sources.get(display_index as usize) else {
            return Err(format!("未找到索引为 {display_index} 的活动 Windows 显示器"));
        };
        let raw = query_raw_dpi(src)?;
        let scale_rel = encode_relative_dpi(raw.min_scale_rel, raw.max_scale_rel, target_pct)?;

        let req = DisplayConfigSetDpiScale {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(DISPLAYCONFIG_DEVICE_INFO_SET_DPI_SCALE),
                size: size_of::<DisplayConfigSetDpiScale>() as u32,
                adapterId: src.adapter_id,
                id: src.source_id,
            },
            scale_rel,
        };
        let status = unsafe { DisplayConfigSetDeviceInfo(&req.header) };
        if status != 0 {
            return Err(format!("DisplayConfigSetDeviceInfo 返回错误码 {status}"));
        }
        Ok(get_display_scale(display_index))
    }
}

#[cfg(windows)]
pub use win_impl::{
    get_display_modes, get_display_scale, primary_screen_resolution, restore_all_displays,
    set_display_mode, set_display_scale,
};

#[cfg(not(windows))]
pub fn primary_screen_resolution() -> (u32, u32) {
    (1920, 1080)
}

#[cfg(not(windows))]
pub fn get_display_modes(display_index: u32) -> WinDisplayModesView {
    WinDisplayModesView {
        display_index,
        supported: false,
        ..Default::default()
    }
}

#[cfg(not(windows))]
pub fn set_display_mode(
    display_index: u32,
    _width: u32,
    _height: u32,
    _refresh_hz: u32,
    _restore_on_disconnect: bool,
) -> Result<WinDisplayModesView, String> {
    Err(format!("非 Windows 平台不支持设置显示器 {display_index} 分辨率"))
}

#[cfg(not(windows))]
pub fn restore_all_displays() {}

#[cfg(not(windows))]
pub fn get_display_scale(display_index: u32) -> WinDisplayScaleView {
    WinDisplayScaleView {
        display_index,
        supported: false,
        ..Default::default()
    }
}

#[cfg(not(windows))]
pub fn set_display_scale(
    display_index: u32,
    _target_pct: u32,
) -> Result<WinDisplayScaleView, String> {
    Err(format!("非 Windows 平台不支持设置显示器 {display_index} DPI 缩放"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_and_encodes_4k_recommended_150_dpi_ladder() {
        // 4K 屏：Windows 推荐 150% (min=-2 对应 100%, max=+5 对应 300%)
        let (cur, rec, list) = decode_relative_dpi(-2, 0, 5);
        assert_eq!(cur, 150);
        assert_eq!(rec, 150);
        assert_eq!(list, vec![100, 125, 150, 175, 200, 225, 250, 300]);

        assert_eq!(encode_relative_dpi(-2, 5, 100).unwrap(), -2);
        assert_eq!(encode_relative_dpi(-2, 5, 125).unwrap(), -1);
        assert_eq!(encode_relative_dpi(-2, 5, 150).unwrap(), 0);
        assert_eq!(encode_relative_dpi(-2, 5, 200).unwrap(), 2);
        assert_eq!(encode_relative_dpi(-2, 5, 300).unwrap(), 5);
        assert!(encode_relative_dpi(-2, 5, 350).is_err());
        assert!(encode_relative_dpi(-2, 5, 110).is_err());
    }

    #[test]
    fn decodes_and_encodes_1080p_recommended_100_dpi_ladder() {
        // 1080p 屏：Windows 推荐 100% (min=0, max=3 对应 175%)
        let (cur, rec, list) = decode_relative_dpi(0, 1, 3);
        assert_eq!(cur, 125);
        assert_eq!(rec, 100);
        assert_eq!(list, vec![100, 125, 150, 175]);

        assert_eq!(encode_relative_dpi(0, 3, 100).unwrap(), 0);
        assert_eq!(encode_relative_dpi(0, 3, 125).unwrap(), 1);
        assert_eq!(encode_relative_dpi(0, 3, 175).unwrap(), 3);
        assert!(encode_relative_dpi(0, 3, 200).is_err());
    }

    #[test]
    fn picks_closest_aspect_matched_display_mode() {
        let modes = vec![
            WinDisplayMode { width: 3840, height: 2160, refresh_hz: 60 },
            WinDisplayMode { width: 2560, height: 1440, refresh_hz: 120 },
            WinDisplayMode { width: 1920, height: 1200, refresh_hz: 60 },
            WinDisplayMode { width: 1920, height: 1080, refresh_hz: 144 },
        ];
        // 精确命中 2K
        let m1 = pick_best_mode(&modes, 2560, 1440, 60).unwrap();
        assert_eq!((m1.width, m1.height), (2560, 1440));
        // MacBook 16:10 客户端 (1728×1117) 优先匹配同比例 1920×1200
        let m2 = pick_best_mode(&modes, 1728, 1117, 60).unwrap();
        assert_eq!((m2.width, m2.height), (1920, 1200));
    }
}
