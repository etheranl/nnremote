//! 跨平台可测的 Windows 客户端持久化配置（`%APPDATA%\NNRemote\config.json`）。

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::types::{
    WinPolicyKind, WinResolutionMode, WinStatsOverlayMode, WinStatsOverlayPosition,
    WinUpdateFrequency, WinViewScaleMode,
};

fn default_true() -> bool {
    true
}

fn default_fps() -> u32 {
    60
}

fn default_opacity_pct() -> u8 {
    80
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WinAppConfig {
    pub policy: WinPolicyKind,
    pub relay_url: String,
    #[serde(default)]
    pub host_udp_port: u16,
    pub clipboard_sync: bool,
    pub audio_enabled: bool,
    pub auto_start_host: bool,
    pub auto_reconnect: bool,
    pub minimize_to_tray: bool,
    #[serde(default)]
    pub resolution_mode: WinResolutionMode,
    #[serde(default = "default_true")]
    pub restore_display_on_disconnect: bool,
    #[serde(default)]
    pub view_scale_mode: WinViewScaleMode,
    #[serde(default = "default_fps")]
    pub target_fps: u32,
    #[serde(default)]
    pub max_bitrate_mbps: u32,
    #[serde(default)]
    pub show_remote_cursor: bool,
    #[serde(default)]
    pub prefer_444: bool,
    #[serde(default)]
    pub prefer_hdr: bool,
    #[serde(default)]
    pub stats_overlay_mode: WinStatsOverlayMode,
    #[serde(default)]
    pub stats_overlay_position: WinStatsOverlayPosition,
    #[serde(default = "default_opacity_pct")]
    pub stats_overlay_opacity_pct: u8,
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    #[serde(default)]
    pub update_frequency: WinUpdateFrequency,
    #[serde(default)]
    pub auto_download_updates: bool,
    #[serde(default)]
    pub custom_update_mirror: String,
    #[serde(default)]
    pub skipped_update_version: String,
    #[serde(default)]
    pub last_update_check_unix_s: u64,
}

impl Default for WinAppConfig {
    fn default() -> Self {
        Self {
            policy: WinPolicyKind::Auto,
            relay_url: String::new(),
            host_udp_port: 0,
            clipboard_sync: true,
            audio_enabled: true,
            auto_start_host: false,
            auto_reconnect: true,
            minimize_to_tray: true,
            resolution_mode: WinResolutionMode::KeepHost,
            restore_display_on_disconnect: true,
            view_scale_mode: WinViewScaleMode::Fit,
            target_fps: 60,
            max_bitrate_mbps: 0,
            show_remote_cursor: false,
            prefer_444: false,
            prefer_hdr: false,
            stats_overlay_mode: WinStatsOverlayMode::Compact,
            stats_overlay_position: WinStatsOverlayPosition::TopCenter,
            stats_overlay_opacity_pct: 80,
            auto_check_updates: true,
            update_frequency: WinUpdateFrequency::Daily,
            auto_download_updates: false,
            custom_update_mirror: String::new(),
            skipped_update_version: String::new(),
            last_update_check_unix_s: 0,
        }
    }
}

impl WinAppConfig {
    pub fn load_or_default(data_root: &Path) -> Self {
        let p = data_root.join("config.json");
        fs::read_to_string(&p)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, data_root: &Path) {
        let _ = fs::create_dir_all(data_root);
        let p = data_root.join("config.json");
        let tmp = data_root.join("config.json.tmp");
        if let Ok(json) = serde_json::to_string_pretty(self) {
            if fs::write(&tmp, json).is_ok() {
                let _ = fs::rename(&tmp, &p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_and_defaults() {
        let dir = std::env::temp_dir().join(format!(
            "nn-win-cfg-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut cfg = WinAppConfig::load_or_default(&dir);
        assert_eq!(cfg.policy, WinPolicyKind::Auto);
        assert!(cfg.audio_enabled);
        assert!(cfg.auto_reconnect);
        assert!(cfg.minimize_to_tray);

        cfg.policy = WinPolicyKind::AllowSelfHostedWan;
        cfg.relay_url = "https://relay.example.com".into();
        cfg.host_udp_port = 8000;
        cfg.auto_start_host = true;
        cfg.stats_overlay_mode = WinStatsOverlayMode::Detailed;
        cfg.stats_overlay_opacity_pct = 65;
        cfg.auto_download_updates = true;
        cfg.custom_update_mirror = "https://dl.example.com/latest.json".into();
        cfg.save(&dir);

        let reloaded = WinAppConfig::load_or_default(&dir);
        assert_eq!(reloaded, cfg);
        let _ = fs::remove_dir_all(&dir);
    }
}
