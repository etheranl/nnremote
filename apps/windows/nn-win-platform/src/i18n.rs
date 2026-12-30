//! Windows 4-language UI internationalization (`en` primary, `zh-CN`, `ru`, `fr`):
//! - Defaults to `Auto` (reads Windows `GetUserDefaultUILanguage()`, falling back to English);
//! - Persists manual selection to `%APPDATA%\NNRemote\language.txt` and applies live to all Win32 controls.

use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WinLangPref {
    #[default]
    Auto,
    En,
    ZhCn,
    Ru,
    Fr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WinLang {
    #[default]
    En,
    ZhCn,
    Ru,
    Fr,
}

impl WinLangPref {
    pub fn from_index(idx: usize) -> Self {
        match idx {
            1 => Self::En,
            2 => Self::ZhCn,
            3 => Self::Ru,
            4 => Self::Fr,
            _ => Self::Auto,
        }
    }

    pub fn to_index(self) -> usize {
        match self {
            Self::Auto => 0,
            Self::En => 1,
            Self::ZhCn => 2,
            Self::Ru => 3,
            Self::Fr => 4,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::En => "en",
            Self::ZhCn => "zh-CN",
            Self::Ru => "ru",
            Self::Fr => "fr",
        }
    }

    pub fn from_code(raw: &str) -> Self {
        let low = raw.trim().to_ascii_lowercase();
        if low.starts_with("en") {
            Self::En
        } else if low.starts_with("zh") {
            Self::ZhCn
        } else if low.starts_with("ru") {
            Self::Ru
        } else if low.starts_with("fr") {
            Self::Fr
        } else {
            Self::Auto
        }
    }

    pub fn resolve(self) -> WinLang {
        match self {
            Self::Auto => detect_system_lang(),
            Self::En => WinLang::En,
            Self::ZhCn => WinLang::ZhCn,
            Self::Ru => WinLang::Ru,
            Self::Fr => WinLang::Fr,
        }
    }
}

/// Maps Windows Primary Language ID (`LANGID & 0x03FF`) to supported `WinLang`.
pub fn lang_from_primary_id(primary_id: u16) -> WinLang {
    match primary_id {
        0x04 => WinLang::ZhCn, // LANG_CHINESE
        0x19 => WinLang::Ru,   // LANG_RUSSIAN
        0x0C => WinLang::Fr,   // LANG_FRENCH
        _ => WinLang::En,      // Default primary language: English
    }
}

pub fn detect_system_lang() -> WinLang {
    #[cfg(windows)]
    {
        let lang_id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
        lang_from_primary_id(lang_id & 0x03FF)
    }
    #[cfg(not(windows))]
    {
        for var in ["LC_ALL", "LANG"] {
            if let Ok(v) = std::env::var(var) {
                let low = v.to_ascii_lowercase();
                if low.starts_with("zh") {
                    return WinLang::ZhCn;
                }
                if low.starts_with("ru") {
                    return WinLang::Ru;
                }
                if low.starts_with("fr") {
                    return WinLang::Fr;
                }
                if low.starts_with("en") {
                    return WinLang::En;
                }
            }
        }
        WinLang::En
    }
}

fn pref_file_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("LOCALAPPDATA"))
        .map(|base| PathBuf::from(base).join("NNRemote").join("language.txt"))
}

pub fn load_lang_pref() -> WinLangPref {
    pref_file_path()
        .and_then(|p| fs::read_to_string(p).ok())
        .map(|s| WinLangPref::from_code(&s))
        .unwrap_or(WinLangPref::Auto)
}

pub fn save_lang_pref(pref: WinLangPref) {
    if let Some(p) = pref_file_path() {
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(p, pref.code());
    }
}

pub fn t(lang: WinLang, key: &str) -> &'static str {
    match (lang, key) {
        // English (Primary)
        (WinLang::En, "window.title") => "NNRemote",
        (WinLang::En, "settings.title") => "NNRemote Settings",
        (WinLang::En, "host.idle_title") => "Share this PC securely",
        (WinLang::En, "host.idle_hint") => "Get a one-time code and QR code. No account needed. Stop sharing at any time.",
        (WinLang::En, "ctrl.placeholder") => "Paste a connection code",
        (WinLang::En, "ctrl.clear") => "Clear",
        (WinLang::En, "ctrl.hint") => "Ask the other person to share their code.",
        (WinLang::En, "ctrl.hint_saved") => "Computers appear here after the first connection. Next time, connect without a code.",
        (WinLang::En, "host.starting") => "Starting…",
        (WinLang::En, "ctrl.connecting") => "Connecting…",
        (WinLang::En, "ctrl.reconnecting") => "Reconnecting…",
        (WinLang::En, "settings.general") => "General",
        (WinLang::En, "settings.network") => "Network",
        (WinLang::En, "settings.display") => "Display",
        (WinLang::En, "settings.security") => "Security",
        (WinLang::En, "settings.updates") => "Updates",
        (WinLang::En, "settings.cursor") => "Show remote cursor",
        (WinLang::En, "settings.view_only") => "Allow viewing only with new codes",
        (WinLang::En, "settings.network_hint") => "Changes apply to new connections. Stop sharing to change the port.",
        (WinLang::En, "top.settings") => "Settings",
        (WinLang::En, "settings.sec.network") => "Network & Hole-Punching",
        (WinLang::En, "settings.sec.experience") => "Experience & System",
        (WinLang::En, "settings.sec.security") => "Security & Allowed Devices",
        (WinLang::En, "lang.auto") => "System Default",
        (WinLang::En, "top.lang") => "Language:",
        (WinLang::En, "top.policy") => "Network Mode:",
        (WinLang::En, "policy.auto") => "Auto (Fastest Path · Recommended)",
        (WinLang::En, "policy.public_p2p") => "Public P2P Hole-Punch (Internet Direct)",
        (WinLang::En, "policy.lan_only") => "LAN Only (No Internet / Tailscale)",
        (WinLang::En, "policy.tailnet") => "Tailscale Only (No Internet / LAN)",
        (WinLang::En, "policy.lan_tailnet") => "LAN + Tailscale (No Internet)",
        (WinLang::En, "policy.wan") => "Self-Hosted Relay (WAN)",
        (WinLang::En, "channel.header") => "Channel Speed · Latency · Max Bandwidth",
        (WinLang::En, "channel.empty") => "Connect to view live speed, latency and max bandwidth per channel.",
        (WinLang::En, "top.relay") => "Relay URL:",
        (WinLang::En, "top.clipboard") => "Clipboard Sync",
        (WinLang::En, "host.header") => "Share This PC",
        (WinLang::En, "host.state_on") => "Sharing",
        (WinLang::En, "host.state_off") => "Standby",
        (WinLang::En, "host.start") => "Start Sharing",
        (WinLang::En, "host.stop") => "Stop Sharing",
        (WinLang::En, "host.readonly") => "View Only",
        (WinLang::En, "host.reissue") => "New Code",
        (WinLang::En, "host.expired") => "Code expired",
        (WinLang::En, "host.renew_hint") => "Create a new code to let another device connect.",
        (WinLang::En, "host.copied") => "Copied",
        (WinLang::En, "host.copy") => "Copy Code",
        (WinLang::En, "host.id_lbl") => "Device EndpointId:",
        (WinLang::En, "host.ticket_lbl") => "One-Time Pairing Code:",
        (WinLang::En, "host.auth_lbl") => "Devices Allowed Here:",
        (WinLang::En, "host.qr_lbl") => "Scan with NNRemote on mobile",
        (WinLang::En, "host.revoke") => "Revoke Selected",
        (WinLang::En, "host.refresh_win") => "Refresh Windows",
        (WinLang::En, "host.active_tag") => "[Active]",
        (WinLang::En, "host.revoked_tag") => "[Revoked]",
        (WinLang::En, "ctrl.header") => "Connect to a Computer",
        (WinLang::En, "ctrl.ticket_lbl") => "Paste pairing code (nnr1:...):",
        (WinLang::En, "ctrl.paste") => "Paste",
        (WinLang::En, "ctrl.connect") => "Connect",
        (WinLang::En, "ctrl.disconnect") => "Disconnect",
        (WinLang::En, "ctrl.path_prefix") => "Path:",
        (WinLang::En, "ctrl.disconnected") => "Not connected",
        (WinLang::En, "ctrl.connected") => "Connected",
        (WinLang::En, "ctrl.saved_lbl") => "Computers You've Connected To:",
        (WinLang::En, "ctrl.reconnect") => "Reconnect",
        (WinLang::En, "ctrl.win_lbl") => "Remote Windows:",
        (WinLang::En, "ctrl.open_win") => "Open Window",
        (WinLang::En, "ctrl.open_display") => "Full Screen",
        (WinLang::En, "ctrl.refresh_win") => "Refresh",
        (WinLang::En, "status.prefix") => "Status:",
        (WinLang::En, "status.ready") => "Ready",
        (WinLang::En, "status.copied") => "Copied pairing code to clipboard",
        (WinLang::En, "top.audio") => "Audio",
        (WinLang::En, "top.autologin") => "Start with Windows",
        (WinLang::En, "top.uac_svc") => "Enable Full Control (Admin + Firewall)",
        (WinLang::En, "top.uac_svc_ready") => "Full Control Active (Admin Ready · Repair)",
        (WinLang::En, "ctrl.send_file") => "Send File",
        (WinLang::En, "ctrl.scale_lbl") => "Scale:",
        (WinLang::En, "ctrl.scale_rec") => "Rec.",
        (WinLang::En, "ctrl.res_match") => "Match This PC",
        (WinLang::En, "ctrl.res_restore") => "Restore Native",
        (WinLang::En, "set.res_lbl") => "Resolution:",
        (WinLang::En, "set.res.keep") => "Keep Host",
        (WinLang::En, "set.res.match") => "Match Client",
        (WinLang::En, "set.view_lbl") => "View:",
        (WinLang::En, "set.view.fit") => "Fit",
        (WinLang::En, "set.view.fill") => "Fill",
        (WinLang::En, "set.view.orig") => "1:1",
        (WinLang::En, "set.fps_lbl") => "FPS:",
        (WinLang::En, "set.br_lbl") => "Bitrate:",
        (WinLang::En, "set.br.auto") => "Auto",
        (WinLang::En, "set.restore_disp") => "Restore Host Display on Disconnect",
        (WinLang::En, "ctrl.open_downloads") => "Downloads",
        (WinLang::En, "ctrl.auto_reconnect") => "Auto-Reconnect",
        (WinLang::En, "tray.open") => "Open NNRemote",
        (WinLang::En, "tray.copy_ticket") => "Copy Pairing Ticket",
        (WinLang::En, "tray.quit") => "Quit NNRemote",
        (WinLang::En, "status.tray_hint") => "Host is running in the system tray",
        (WinLang::En, "status.uac_req") => "Requested UAC elevation to register unattended service",
        (WinLang::En, "host.udp_port") => "UDP Port (0=Auto):",
        (WinLang::En, "nat.DIRECT_P2P") => "Direct P2P (lowest latency)",
        (WinLang::En, "nat.READY_IPV6_DIRECT") => "IPv6 + UPnP ready",
        (WinLang::En, "nat.READY_CONE_NAT") => "Cone NAT + UPnP ready",
        (WinLang::En, "nat.SYMMETRIC_NAT_RELAY") => "Symmetric NAT/CGNAT (Relay; try UPnP/port/Tailscale)",
        (WinLang::En, "nat.UDP_BLOCKED_RELAY") => "UDP blocked (443 Relay)",
        (WinLang::En, "nat.CAPTIVE_PORTAL") => "Captive portal Wi-Fi",
        (WinLang::En, "nat.PRIVATE_POLICY_ONLY") => "Private LAN/Tailscale mode",
        (WinLang::En, "nat.RELAY_FALLBACK") => "Encrypted Relay (upgrading P2P)",
        (WinLang::En, "nat.PROBING") => "Probing NAT...",
        (WinLang::En, "host.controlled_by") => "Controlled by",
        (WinLang::En, "host.viewed_by") => "Viewed by",
        (WinLang::En, "host.disconnect_peer") => "Disconnect",
        (WinLang::En, "hud.label") => "Stats HUD:",
        (WinLang::En, "hud.off") => "Off",
        (WinLang::En, "hud.compact") => "Compact",
        (WinLang::En, "hud.detailed") => "Detailed",
        (WinLang::En, "update.check") => "Check Update",
        (WinLang::En, "update.auto") => "Auto Check Updates",
        (WinLang::En, "update.install") => "Install",
        (WinLang::En, "update.available") => "Update available",
        (WinLang::En, "update.latest") => "Up to date",
        (WinLang::En, "update.verifying") => "Verifying SHA-256...",
        (WinLang::En, "update.ready") => "Update verified (SHA-256) - launching installer",
        (WinLang::En, "update.sha_fail") => "SHA-256 verification failed; update aborted",

        // Simplified Chinese
        (WinLang::ZhCn, "window.title") => "NNRemote",
        (WinLang::ZhCn, "settings.title") => "NNRemote 设置",
        (WinLang::ZhCn, "host.idle_title") => "一键安全共享这台电脑",
        (WinLang::ZhCn, "host.idle_hint") => "开启后自动生成一次性二维码与连接码，无需注册账号，随时可关闭或撤销设备授权。",
        (WinLang::ZhCn, "ctrl.placeholder") => "粘贴对方的连接码",
        (WinLang::ZhCn, "ctrl.clear") => "清除",
        (WinLang::ZhCn, "ctrl.hint") => "请对方开启共享，复制连接码发给你",
        (WinLang::ZhCn, "ctrl.hint_saved") => "首次连接后会自动保存在这里，下次无需连接码。",
        (WinLang::ZhCn, "host.starting") => "正在开启…",
        (WinLang::ZhCn, "ctrl.connecting") => "正在连接…",
        (WinLang::ZhCn, "ctrl.reconnecting") => "正在重新连接…",
        (WinLang::ZhCn, "settings.general") => "通用",
        (WinLang::ZhCn, "settings.network") => "网络",
        (WinLang::ZhCn, "settings.display") => "画面",
        (WinLang::ZhCn, "settings.security") => "安全",
        (WinLang::ZhCn, "settings.updates") => "更新",
        (WinLang::ZhCn, "settings.cursor") => "显示远端光标",
        (WinLang::ZhCn, "settings.view_only") => "新连接码仅允许查看",
        (WinLang::ZhCn, "settings.network_hint") => "新连接会使用这里的设置。如需修改端口，请先停止本机共享。",
        (WinLang::ZhCn, "top.settings") => "设置",
        (WinLang::ZhCn, "settings.sec.network") => "网络与打洞",
        (WinLang::ZhCn, "settings.sec.experience") => "体验与系统",
        (WinLang::ZhCn, "settings.sec.security") => "安全与可访问设备",
        (WinLang::ZhCn, "lang.auto") => "跟随系统",
        (WinLang::ZhCn, "top.lang") => "界面语言:",
        (WinLang::ZhCn, "top.policy") => "网络策略:",
        (WinLang::ZhCn, "policy.auto") => "自动 (按速度优选最快路径 · 推荐)",
        (WinLang::ZhCn, "policy.public_p2p") => "公网 P2P 打洞 (跨网直连)",
        (WinLang::ZhCn, "policy.lan_only") => "仅局域网 (禁止公网与 Tailscale)",
        (WinLang::ZhCn, "policy.tailnet") => "仅 Tailscale (禁止公网与局域网)",
        (WinLang::ZhCn, "policy.lan_tailnet") => "局域网 + Tailscale (禁止公网)",
        (WinLang::ZhCn, "policy.wan") => "自建公网中继 (私有部署)",
        (WinLang::ZhCn, "channel.header") => "各通道速度 · 延迟 · 最大带宽",
        (WinLang::ZhCn, "channel.empty") => "连接后实时展示局域网 / Tailscale / 公网 P2P / 中继的速度、延迟与最大带宽。",
        (WinLang::ZhCn, "top.relay") => "中继 URL:",
        (WinLang::ZhCn, "top.clipboard") => "剪贴板同步",
        (WinLang::ZhCn, "host.header") => "允许连接本机",
        (WinLang::ZhCn, "host.state_on") => "共享中",
        (WinLang::ZhCn, "host.state_off") => "未开启",
        (WinLang::ZhCn, "host.start") => "开启本机共享",
        (WinLang::ZhCn, "host.stop") => "停止共享",
        (WinLang::ZhCn, "host.readonly") => "仅查看",
        (WinLang::ZhCn, "host.reissue") => "换新码",
        (WinLang::ZhCn, "host.expired") => "连接码已过期",
        (WinLang::ZhCn, "host.renew_hint") => "换一个新码，让其他设备连接这台电脑。",
        (WinLang::ZhCn, "host.copied") => "已复制",
        (WinLang::ZhCn, "host.copy") => "复制连接码",
        (WinLang::ZhCn, "host.id_lbl") => "本机设备标识 (EndpointId):",
        (WinLang::ZhCn, "host.ticket_lbl") => "一次性连接码:",
        (WinLang::ZhCn, "host.auth_lbl") => "可访问本机的设备:",
        (WinLang::ZhCn, "host.qr_lbl") => "用手机上的 NNRemote 扫码连接",
        (WinLang::ZhCn, "host.revoke") => "撤销选中授权",
        (WinLang::ZhCn, "host.refresh_win") => "刷新本机窗口",
        (WinLang::ZhCn, "host.active_tag") => "[生效]",
        (WinLang::ZhCn, "host.revoked_tag") => "[已撤销]",
        (WinLang::ZhCn, "ctrl.header") => "连接到其他电脑",
        (WinLang::ZhCn, "ctrl.ticket_lbl") => "粘贴对方的连接码:",
        (WinLang::ZhCn, "ctrl.paste") => "粘贴",
        (WinLang::ZhCn, "ctrl.connect") => "连接",
        (WinLang::ZhCn, "ctrl.disconnect") => "断开",
        (WinLang::ZhCn, "ctrl.path_prefix") => "连接状态:",
        (WinLang::ZhCn, "ctrl.disconnected") => "未连接",
        (WinLang::ZhCn, "ctrl.connected") => "已连接",
        (WinLang::ZhCn, "ctrl.saved_lbl") => "我连接过的电脑:",
        (WinLang::ZhCn, "ctrl.reconnect") => "重连选中电脑",
        (WinLang::ZhCn, "ctrl.win_lbl") => "远端窗口:",
        (WinLang::ZhCn, "ctrl.open_win") => "打开窗口",
        (WinLang::ZhCn, "ctrl.open_display") => "打开整屏",
        (WinLang::ZhCn, "ctrl.refresh_win") => "刷新",
        (WinLang::ZhCn, "status.prefix") => "状态:",
        (WinLang::ZhCn, "status.ready") => "就绪",
        (WinLang::ZhCn, "status.copied") => "已复制连接码到剪贴板",
        (WinLang::ZhCn, "top.audio") => "系统音频",
        (WinLang::ZhCn, "top.autologin") => "开机自启",
        (WinLang::ZhCn, "top.uac_svc") => "开启完整控制权限（提权 + 防火墙）",
        (WinLang::ZhCn, "top.uac_svc_ready") => "已启用管理员控制权限（点击可修复防火墙/服务）",
        (WinLang::ZhCn, "ctrl.send_file") => "发送文件",
        (WinLang::ZhCn, "ctrl.scale_lbl") => "缩放:",
        (WinLang::ZhCn, "ctrl.scale_rec") => "推荐",
        (WinLang::ZhCn, "ctrl.res_match") => "自适应本机",
        (WinLang::ZhCn, "ctrl.res_restore") => "恢复原分辨率",
        (WinLang::ZhCn, "set.res_lbl") => "连入分辨率:",
        (WinLang::ZhCn, "set.res.keep") => "保持被控端",
        (WinLang::ZhCn, "set.res.match") => "自适应本机",
        (WinLang::ZhCn, "set.view_lbl") => "画面:",
        (WinLang::ZhCn, "set.view.fit") => "适应",
        (WinLang::ZhCn, "set.view.fill") => "铺满",
        (WinLang::ZhCn, "set.view.orig") => "1:1",
        (WinLang::ZhCn, "set.fps_lbl") => "帧率:",
        (WinLang::ZhCn, "set.br_lbl") => "码率:",
        (WinLang::ZhCn, "set.br.auto") => "自动",
        (WinLang::ZhCn, "set.restore_disp") => "断开自动恢复被控端分辨率与缩放",
        (WinLang::ZhCn, "ctrl.open_downloads") => "下载目录",
        (WinLang::ZhCn, "ctrl.auto_reconnect") => "断线重连",
        (WinLang::ZhCn, "tray.open") => "打开 NNRemote 主界面",
        (WinLang::ZhCn, "tray.copy_ticket") => "复制配对票据",
        (WinLang::ZhCn, "tray.quit") => "完全退出 NNRemote",
        (WinLang::ZhCn, "status.tray_hint") => "被控端已最小化至系统托盘继续运行",
        (WinLang::ZhCn, "status.uac_req") => "已拉起 UAC 提权注册无人值守服务（支持锁屏/管理员弹窗）",
        (WinLang::ZhCn, "host.udp_port") => "UDP 端口(0自动):",
        (WinLang::ZhCn, "nat.DIRECT_P2P") => "直连 P2P（最低延迟）",
        (WinLang::ZhCn, "nat.READY_IPV6_DIRECT") => "公网 IPv6 + UPnP 就绪",
        (WinLang::ZhCn, "nat.READY_CONE_NAT") => "锥形 NAT + UPnP 就绪",
        (WinLang::ZhCn, "nat.SYMMETRIC_NAT_RELAY") => "对称 NAT/CGNAT（中继兜底；建议开 UPnP/固定端口/Tailscale）",
        (WinLang::ZhCn, "nat.UDP_BLOCKED_RELAY") => "外网 UDP 受限（443 加密中继）",
        (WinLang::ZhCn, "nat.CAPTIVE_PORTAL") => "需网页认证 Wi-Fi",
        (WinLang::ZhCn, "nat.PRIVATE_POLICY_ONLY") => "私有隔离模式（仅 LAN/Tailscale）",
        (WinLang::ZhCn, "nat.RELAY_FALLBACK") => "加密中继连通（尝试 P2P 升级）",
        (WinLang::ZhCn, "nat.PROBING") => "正在探测 NAT…",
        (WinLang::ZhCn, "host.controlled_by") => "正被控制",
        (WinLang::ZhCn, "host.viewed_by") => "正被观看",
        (WinLang::ZhCn, "host.disconnect_peer") => "断开连入",
        (WinLang::ZhCn, "hud.label") => "性能看板:",
        (WinLang::ZhCn, "hud.off") => "隐藏",
        (WinLang::ZhCn, "hud.compact") => "紧凑",
        (WinLang::ZhCn, "hud.detailed") => "详细",
        (WinLang::ZhCn, "update.check") => "检查更新",
        (WinLang::ZhCn, "update.auto") => "自动检查更新",
        (WinLang::ZhCn, "update.install") => "下载并安装更新",
        (WinLang::ZhCn, "update.available") => "发现新版本",
        (WinLang::ZhCn, "update.latest") => "已是最新版本",
        (WinLang::ZhCn, "update.verifying") => "正在校验 SHA-256…",
        (WinLang::ZhCn, "update.ready") => "SHA-256 校验通过，正在启动安装程序",
        (WinLang::ZhCn, "update.sha_fail") => "SHA-256 校验失败，已中止安装",

        // Russian
        (WinLang::Ru, "window.title") => "NNRemote",
        (WinLang::Ru, "settings.title") => "Настройки NNRemote",
        (WinLang::Ru, "host.idle_title") => "Безопасный доступ к ПК",
        (WinLang::Ru, "host.idle_hint") => "Включите доступ, чтобы получить одноразовый код и QR-код. Аккаунт не нужен.",
        (WinLang::Ru, "ctrl.placeholder") => "Вставьте код подключения",
        (WinLang::Ru, "ctrl.clear") => "Очистить",
        (WinLang::Ru, "ctrl.hint") => "Попросите прислать код подключения.",
        (WinLang::Ru, "ctrl.hint_saved") => "После первого подключения компьютер появится здесь. Повторный ввод кода не нужен.",
        (WinLang::Ru, "host.starting") => "Запуск…",
        (WinLang::Ru, "ctrl.connecting") => "Подключение…",
        (WinLang::Ru, "ctrl.reconnecting") => "Повторное подключение…",
        (WinLang::Ru, "settings.general") => "Основные",
        (WinLang::Ru, "settings.network") => "Сеть",
        (WinLang::Ru, "settings.display") => "Изображение",
        (WinLang::Ru, "settings.security") => "Безопасность",
        (WinLang::Ru, "settings.updates") => "Обновления",
        (WinLang::Ru, "settings.cursor") => "Показывать удалённый курсор",
        (WinLang::Ru, "settings.view_only") => "Создавать коды только для просмотра",
        (WinLang::Ru, "settings.network_hint") => "Настройки действуют для новых подключений. Чтобы изменить порт, отключите доступ.",
        (WinLang::Ru, "top.settings") => "Настройки",
        (WinLang::Ru, "settings.sec.network") => "Сеть и NAT",
        (WinLang::Ru, "settings.sec.experience") => "Система и медиа",
        (WinLang::Ru, "settings.sec.security") => "Безопасность и устройства",
        (WinLang::Ru, "top.lang") => "Язык:",
        (WinLang::Ru, "host.header") => "Этот ПК",
        (WinLang::Ru, "host.state_on") => "Активен",
        (WinLang::Ru, "host.state_off") => "Выкл",
        (WinLang::Ru, "ctrl.header") => "Подключиться к ПК",
        (WinLang::Ru, "ctrl.paste") => "Вставить",
        (WinLang::Ru, "lang.auto") => "Язык системы",
        (WinLang::Ru, "top.policy") => "Сеть:",
        (WinLang::Ru, "policy.auto") => "Авто (быстрейший путь · реком.)",
        (WinLang::Ru, "policy.public_p2p") => "Публичный P2P (прямой NAT)",
        (WinLang::Ru, "policy.lan_only") => "Только LAN (без интернета)",
        (WinLang::Ru, "policy.tailnet") => "Только Tailscale",
        (WinLang::Ru, "policy.lan_tailnet") => "LAN + Tailscale (без интернета)",
        (WinLang::Ru, "policy.wan") => "Свой ретранслятор (WAN)",
        (WinLang::Ru, "channel.header") => "Каналы: скорость · задержка · макс. полоса",
        (WinLang::Ru, "channel.empty") => "Подключитесь, чтобы увидеть скорость, задержку и макс. полосу каналов.",
        (WinLang::Ru, "top.relay") => "Relay URL:",
        (WinLang::Ru, "top.clipboard") => "Буфер обмена",
        (WinLang::Ru, "host.start") => "Запустить",
        (WinLang::Ru, "host.stop") => "Остановить",
        (WinLang::Ru, "host.readonly") => "Просмотр",
        (WinLang::Ru, "host.reissue") => "Новый код",
        (WinLang::Ru, "host.expired") => "Срок кода истёк",
        (WinLang::Ru, "host.renew_hint") => "Создайте новый код для подключения.",
        (WinLang::Ru, "host.copied") => "Скопировано",
        (WinLang::Ru, "host.copy") => "Копировать",
        (WinLang::Ru, "host.id_lbl") => "EndpointId устройства:",
        (WinLang::Ru, "host.ticket_lbl") => "Одноразовый код (nnr1:...):",
        (WinLang::Ru, "host.auth_lbl") => "Доверенные устройства:",
        (WinLang::Ru, "host.qr_lbl") => "QR-код для входа:",
        (WinLang::Ru, "host.revoke") => "Отозвать доступ",
        (WinLang::Ru, "host.refresh_win") => "Обновить окна",
        (WinLang::Ru, "host.active_tag") => "[Активен]",
        (WinLang::Ru, "host.revoked_tag") => "[Отозван]",
        (WinLang::Ru, "ctrl.ticket_lbl") => "Вставьте код (nnr1:...):",
        (WinLang::Ru, "ctrl.connect") => "Войти",
        (WinLang::Ru, "ctrl.disconnect") => "Выйти",
        (WinLang::Ru, "ctrl.path_prefix") => "Канал:",
        (WinLang::Ru, "ctrl.disconnected") => "Не подключено",
        (WinLang::Ru, "ctrl.connected") => "Подключено",
        (WinLang::Ru, "ctrl.saved_lbl") => "Сохранённые ПК (в 1 клик):",
        (WinLang::Ru, "ctrl.reconnect") => "Переподключить",
        (WinLang::Ru, "ctrl.win_lbl") => "Удалённые окна:",
        (WinLang::Ru, "ctrl.open_win") => "Открыть окно",
        (WinLang::Ru, "ctrl.open_display") => "Весь экран",
        (WinLang::Ru, "ctrl.refresh_win") => "Обновить",
        (WinLang::Ru, "status.prefix") => "Статус:",
        (WinLang::Ru, "status.ready") => "Готово",
        (WinLang::Ru, "status.copied") => "Код скопирован в буфер обмена",
        (WinLang::Ru, "top.audio") => "Звук",
        (WinLang::Ru, "top.autologin") => "Автозапуск",
        (WinLang::Ru, "top.uac_svc") => "Включить права админа + брандмауэр",
        (WinLang::Ru, "top.uac_svc_ready") => "Права админа активны (проверить)",
        (WinLang::Ru, "ctrl.send_file") => "Файл",
        (WinLang::Ru, "ctrl.scale_lbl") => "Масштаб:",
        (WinLang::Ru, "ctrl.scale_rec") => "рек.",
        (WinLang::Ru, "ctrl.res_match") => "Как мой ПК",
        (WinLang::Ru, "ctrl.res_restore") => "Исходное",
        (WinLang::Ru, "set.res_lbl") => "Экран:",
        (WinLang::Ru, "set.res.keep") => "Хост",
        (WinLang::Ru, "set.res.match") => "Мой экран",
        (WinLang::Ru, "set.view_lbl") => "Вид:",
        (WinLang::Ru, "set.view.fit") => "Вписать",
        (WinLang::Ru, "set.view.fill") => "Заполнить",
        (WinLang::Ru, "set.view.orig") => "1:1",
        (WinLang::Ru, "set.fps_lbl") => "FPS:",
        (WinLang::Ru, "set.br_lbl") => "Битрейт:",
        (WinLang::Ru, "set.br.auto") => "Авто",
        (WinLang::Ru, "set.restore_disp") => "Восстанавливать экран хоста при выходе",
        (WinLang::Ru, "ctrl.open_downloads") => "Загрузки",
        (WinLang::Ru, "ctrl.auto_reconnect") => "Автопереподкл.",
        (WinLang::Ru, "tray.open") => "Открыть NNRemote",
        (WinLang::Ru, "tray.copy_ticket") => "Копировать код",
        (WinLang::Ru, "tray.quit") => "Выйти из NNRemote",
        (WinLang::Ru, "status.tray_hint") => "Host работает в системном трее",
        (WinLang::Ru, "status.uac_req") => "Запрошен UAC для установки службы",
        (WinLang::Ru, "host.udp_port") => "UDP порт (0=авто):",
        (WinLang::Ru, "nat.DIRECT_P2P") => "Прямой P2P (мин. задержка)",
        (WinLang::Ru, "nat.READY_IPV6_DIRECT") => "IPv6 + UPnP готовы",
        (WinLang::Ru, "nat.READY_CONE_NAT") => "Cone NAT + UPnP готовы",
        (WinLang::Ru, "nat.SYMMETRIC_NAT_RELAY") => "Симм. NAT/CGNAT (ретранслятор; UPnP/порт/Tailscale)",
        (WinLang::Ru, "nat.UDP_BLOCKED_RELAY") => "UDP заблокирован (ретранслятор 443)",
        (WinLang::Ru, "nat.CAPTIVE_PORTAL") => "Wi-Fi с порталом входа",
        (WinLang::Ru, "nat.PRIVATE_POLICY_ONLY") => "Приватный LAN/Tailscale",
        (WinLang::Ru, "nat.RELAY_FALLBACK") => "Ретранслятор (попытка P2P)",
        (WinLang::Ru, "nat.PROBING") => "Анализ NAT…",
        (WinLang::Ru, "host.controlled_by") => "Управляет",
        (WinLang::Ru, "host.viewed_by") => "Смотрит",
        (WinLang::Ru, "host.disconnect_peer") => "Отключить",
        (WinLang::Ru, "hud.label") => "HUD:",
        (WinLang::Ru, "hud.off") => "Выкл",
        (WinLang::Ru, "hud.compact") => "Компактно",
        (WinLang::Ru, "hud.detailed") => "Подробно",
        (WinLang::Ru, "update.check") => "Обновления",
        (WinLang::Ru, "update.auto") => "Автопроверка обновлений",
        (WinLang::Ru, "update.install") => "Установить",
        (WinLang::Ru, "update.available") => "Доступно обновление",
        (WinLang::Ru, "update.latest") => "Актуальная версия",
        (WinLang::Ru, "update.verifying") => "Проверка SHA-256…",
        (WinLang::Ru, "update.ready") => "SHA-256 ок, запуск установщика",
        (WinLang::Ru, "update.sha_fail") => "Ошибка SHA-256, установка отменена",

        // French
        (WinLang::Fr, "window.title") => "NNRemote",
        (WinLang::Fr, "settings.title") => "Réglages NNRemote",
        (WinLang::Fr, "host.idle_title") => "Partagez ce PC en toute sécurité",
        (WinLang::Fr, "host.idle_hint") => "Un code unique et un QR code sont créés sans compte. Arrêtez le partage à tout moment.",
        (WinLang::Fr, "ctrl.placeholder") => "Collez le code de connexion",
        (WinLang::Fr, "ctrl.clear") => "Effacer",
        (WinLang::Fr, "ctrl.hint") => "Demandez le code de connexion.",
        (WinLang::Fr, "ctrl.hint_saved") => "Après la première connexion, retrouvez vos ordinateurs ici pour vous reconnecter sans code.",
        (WinLang::Fr, "host.starting") => "Démarrage…",
        (WinLang::Fr, "ctrl.connecting") => "Connexion…",
        (WinLang::Fr, "ctrl.reconnecting") => "Reconnexion…",
        (WinLang::Fr, "settings.general") => "Général",
        (WinLang::Fr, "settings.network") => "Réseau",
        (WinLang::Fr, "settings.display") => "Affichage",
        (WinLang::Fr, "settings.security") => "Sécurité",
        (WinLang::Fr, "settings.updates") => "Mises à jour",
        (WinLang::Fr, "settings.cursor") => "Afficher le curseur distant",
        (WinLang::Fr, "settings.view_only") => "Générer des codes en lecture seule",
        (WinLang::Fr, "settings.network_hint") => "Les modifications concernent les prochaines connexions. Arrêtez le partage pour changer le port.",
        (WinLang::Fr, "top.settings") => "Réglages",
        (WinLang::Fr, "settings.sec.network") => "Réseau & NAT",
        (WinLang::Fr, "settings.sec.experience") => "Expérience & Système",
        (WinLang::Fr, "settings.sec.security") => "Sécurité & Appareils",
        (WinLang::Fr, "top.lang") => "Langue :",
        (WinLang::Fr, "host.header") => "Partager ce PC",
        (WinLang::Fr, "host.state_on") => "Actif",
        (WinLang::Fr, "host.state_off") => "Inactif",
        (WinLang::Fr, "ctrl.header") => "Se connecter à un PC",
        (WinLang::Fr, "ctrl.paste") => "Coller",
        (WinLang::Fr, "lang.auto") => "Système",
        (WinLang::Fr, "top.policy") => "Réseau :",
        (WinLang::Fr, "policy.auto") => "Auto (chemin le plus rapide · recom.)",
        (WinLang::Fr, "policy.public_p2p") => "P2P public direct (traversée NAT)",
        (WinLang::Fr, "policy.lan_only") => "LAN uniquement (sans Internet)",
        (WinLang::Fr, "policy.tailnet") => "Tailscale uniquement",
        (WinLang::Fr, "policy.lan_tailnet") => "LAN + Tailscale (sans Internet)",
        (WinLang::Fr, "policy.wan") => "Relais auto-hébergé (WAN)",
        (WinLang::Fr, "channel.header") => "Canaux : débit · latence · bande passante max",
        (WinLang::Fr, "channel.empty") => "Connectez-vous pour afficher le débit, la latence et la bande passante max.",
        (WinLang::Fr, "top.relay") => "Relais URL :",
        (WinLang::Fr, "top.clipboard") => "Presse-papiers",
        (WinLang::Fr, "host.start") => "Démarrer",
        (WinLang::Fr, "host.stop") => "Arrêter",
        (WinLang::Fr, "host.readonly") => "Lecture seule",
        (WinLang::Fr, "host.reissue") => "Nouveau",
        (WinLang::Fr, "host.expired") => "Code expiré",
        (WinLang::Fr, "host.renew_hint") => "Créez un nouveau code pour vous connecter.",
        (WinLang::Fr, "host.copied") => "Code copié",
        (WinLang::Fr, "host.copy") => "Copier",
        (WinLang::Fr, "host.id_lbl") => "EndpointId de l'appareil :",
        (WinLang::Fr, "host.ticket_lbl") => "Ticket d'appairage unique (nnr1:...) :",
        (WinLang::Fr, "host.auth_lbl") => "Appareils autorisés :",
        (WinLang::Fr, "host.qr_lbl") => "Scanner le QR code :",
        (WinLang::Fr, "host.revoke") => "Révoquer",
        (WinLang::Fr, "host.refresh_win") => "Actualiser",
        (WinLang::Fr, "host.active_tag") => "[Actif]",
        (WinLang::Fr, "host.revoked_tag") => "[Révoqué]",
        (WinLang::Fr, "ctrl.ticket_lbl") => "Collez le ticket (nnr1:...) :",
        (WinLang::Fr, "ctrl.connect") => "Connecter",
        (WinLang::Fr, "ctrl.disconnect") => "Quitter",
        (WinLang::Fr, "ctrl.path_prefix") => "Chemin :",
        (WinLang::Fr, "ctrl.disconnected") => "Déconnecté",
        (WinLang::Fr, "ctrl.connected") => "Connecté",
        (WinLang::Fr, "ctrl.saved_lbl") => "PC enregistrés (1 clic) :",
        (WinLang::Fr, "ctrl.reconnect") => "Reconnecter",
        (WinLang::Fr, "ctrl.win_lbl") => "Fenêtres distantes :",
        (WinLang::Fr, "ctrl.open_win") => "Ouvrir fenêtre",
        (WinLang::Fr, "ctrl.open_display") => "Plein écran",
        (WinLang::Fr, "ctrl.refresh_win") => "Actualiser",
        (WinLang::Fr, "status.prefix") => "Statut :",
        (WinLang::Fr, "status.ready") => "Prêt",
        (WinLang::Fr, "status.copied") => "Ticket copié dans le presse-papiers",
        (WinLang::Fr, "top.audio") => "Audio",
        (WinLang::Fr, "top.autologin") => "Démarrage Win",
        (WinLang::Fr, "top.uac_svc") => "Activer contrôle complet (Admin + Pare-feu)",
        (WinLang::Fr, "top.uac_svc_ready") => "Contrôle admin actif (réparer)",
        (WinLang::Fr, "ctrl.send_file") => "Fichier",
        (WinLang::Fr, "ctrl.scale_lbl") => "Échelle :",
        (WinLang::Fr, "ctrl.scale_rec") => "rec.",
        (WinLang::Fr, "ctrl.res_match") => "Mon écran",
        (WinLang::Fr, "ctrl.res_restore") => "Origine",
        (WinLang::Fr, "set.res_lbl") => "Résolution :",
        (WinLang::Fr, "set.res.keep") => "Hôte",
        (WinLang::Fr, "set.res.match") => "Client",
        (WinLang::Fr, "set.view_lbl") => "Vue :",
        (WinLang::Fr, "set.view.fit") => "Ajuster",
        (WinLang::Fr, "set.view.fill") => "Remplir",
        (WinLang::Fr, "set.view.orig") => "1:1",
        (WinLang::Fr, "set.fps_lbl") => "FPS :",
        (WinLang::Fr, "set.br_lbl") => "Débit :",
        (WinLang::Fr, "set.br.auto") => "Auto",
        (WinLang::Fr, "set.restore_disp") => "Rétablir l'écran hôte à la déconnexion",
        (WinLang::Fr, "ctrl.open_downloads") => "Téléchargements",
        (WinLang::Fr, "ctrl.auto_reconnect") => "Reconnexion",
        (WinLang::Fr, "tray.open") => "Ouvrir NNRemote",
        (WinLang::Fr, "tray.copy_ticket") => "Copier le ticket",
        (WinLang::Fr, "tray.quit") => "Quitter NNRemote",
        (WinLang::Fr, "status.tray_hint") => "L'hôte continue dans la zone de notification",
        (WinLang::Fr, "status.uac_req") => "Élévation UAC demandée pour le service",
        (WinLang::Fr, "host.udp_port") => "Port UDP (0=auto):",
        (WinLang::Fr, "nat.DIRECT_P2P") => "P2P direct (latence min.)",
        (WinLang::Fr, "nat.READY_IPV6_DIRECT") => "IPv6 + UPnP prêts",
        (WinLang::Fr, "nat.READY_CONE_NAT") => "NAT cône + UPnP prêts",
        (WinLang::Fr, "nat.SYMMETRIC_NAT_RELAY") => "NAT symétrique (relais ; essayez UPnP/port/Tailscale)",
        (WinLang::Fr, "nat.UDP_BLOCKED_RELAY") => "UDP bloqué (relais 443)",
        (WinLang::Fr, "nat.CAPTIVE_PORTAL") => "Portail captif Wi-Fi",
        (WinLang::Fr, "nat.PRIVATE_POLICY_ONLY") => "Mode privé LAN/Tailscale",
        (WinLang::Fr, "nat.RELAY_FALLBACK") => "Relais chiffré (essai P2P)",
        (WinLang::Fr, "nat.PROBING") => "Analyse NAT…",
        (WinLang::Fr, "host.controlled_by") => "Contrôlé par",
        (WinLang::Fr, "host.viewed_by") => "Vu par",
        (WinLang::Fr, "host.disconnect_peer") => "Couper",
        (WinLang::Fr, "hud.label") => "HUD :",
        (WinLang::Fr, "hud.off") => "Masqué",
        (WinLang::Fr, "hud.compact") => "Compact",
        (WinLang::Fr, "hud.detailed") => "Détaillé",
        (WinLang::Fr, "update.check") => "Mises à jour",
        (WinLang::Fr, "update.auto") => "Vérif. auto des mises à jour",
        (WinLang::Fr, "update.install") => "Installer MàJ",
        (WinLang::Fr, "update.available") => "Mise à jour disponible",
        (WinLang::Fr, "update.latest") => "À jour",
        (WinLang::Fr, "update.verifying") => "Vérification SHA-256…",
        (WinLang::Fr, "update.ready") => "SHA-256 validé, lancement…",
        (WinLang::Fr, "update.sha_fail") => "Échec SHA-256 ; installation annulée",

        (_, k) => match k {
            _ if lang != WinLang::En => t(WinLang::En, k),
            _ => "",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_windows_primary_lang_ids_and_falls_back_to_english() {
        assert_eq!(lang_from_primary_id(0x04), WinLang::ZhCn);
        assert_eq!(lang_from_primary_id(0x19), WinLang::Ru);
        assert_eq!(lang_from_primary_id(0x0C), WinLang::Fr);
        assert_eq!(lang_from_primary_id(0x09), WinLang::En);
        assert_eq!(lang_from_primary_id(0x11), WinLang::En); // Japanese -> English fallback
        assert_eq!(t(WinLang::En, "host.start"), "Start Sharing");
        assert_eq!(t(WinLang::ZhCn, "host.start"), "开启本机共享");
        assert_eq!(t(WinLang::Ru, "host.start"), "Запустить");
        assert_eq!(t(WinLang::Fr, "host.start"), "Démarrer");
    }
}
