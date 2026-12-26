//! `nn-win-platform`: Windows 原生图形采集（WGC / DXGI Desktop Duplication）、
//! Media Foundation 硬件 H.264/HEVC 编解码、WASAPI 系统音频采集与播放、
//! 每远端窗口独立 `HWND` + `System.AppUserModel.ID` + D3D11 SwapChain 渲染（含文件拖放）、
//! `SendInput`（支持 UAC/Winlogon 桌面切换）、隐私感知剪贴板、系统托盘与原生 Win32 控制中心。

pub mod config;
#[cfg(any(test, windows))]
mod control_layout;
pub mod display_scale;
pub mod i18n;
pub mod qr;
pub mod types;

#[cfg(windows)]
pub mod audio;
#[cfg(windows)]
pub mod autostart;
#[cfg(windows)]
pub mod capture;
#[cfg(windows)]
pub mod clipboard;
#[cfg(windows)]
pub mod control_ui;
#[cfg(windows)]
pub mod d3d_window;
#[cfg(windows)]
pub mod input;
#[cfg(windows)]
pub mod mf_codec;
#[cfg(windows)]
pub mod win_http;
#[cfg(windows)]
pub mod window_catalog;

pub use config::WinAppConfig;
pub use types::*;
