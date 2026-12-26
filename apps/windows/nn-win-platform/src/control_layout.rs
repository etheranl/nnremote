//! Win32 layouts use logical 96-DPI units. State and geometry stay testable off Windows.
use crate::types::UiSnapshot;

pub const HOME_SIZE: (i32, i32) = (908, 576);
pub const HOME_MIN: (i32, i32) = (824, 532);
pub const SETTINGS_SIZE: (i32, i32) = (712, 482);

pub fn code_preview(s: &UiSnapshot, now: u64) -> Option<String> {
    let remaining = s.ticket_expires_at.saturating_sub(now);
    if !s.host_running || remaining == 0 || s.current_ticket.is_empty() {
        return None;
    }
    let suffix = s
        .current_ticket
        .char_indices()
        .rev()
        .nth(5)
        .map(|(i, _)| &s.current_ticket[i..])
        .unwrap_or("");
    Some(format!(
        "nnr1:···{suffix}     ·     {:02}:{:02}",
        remaining / 60,
        remaining % 60
    ))
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct HomeMode {
    pub sharing: bool,
    pub expired: bool,
    pub peer: bool,
    pub connected: bool,
    pub connecting: bool,
    pub reconnecting: bool,
    pub saved: bool,
    pub show_scale: bool,
    pub show_resolution: bool,
    pub update: bool,
    pub downloads: bool,
    pub status: bool,
}

impl HomeMode {
    pub fn from_snapshot(s: &UiSnapshot) -> Self {
        let update = &s.update_status;
        Self {
            sharing: s.host_running,
            expired: s.host_running && s.current_ticket.is_empty(),
            peer: s.host_running && !s.active_host_sessions.is_empty(),
            connected: s.controller_connected,
            connecting: s.controller_connecting,
            reconnecting: s.reconnecting,
            saved: !s.known_hosts.is_empty(),
            show_scale: s.controller_connected
                && s.remote_display_scale.supported
                && !s.remote_display_scale.supported_scales_pct.is_empty(),
            show_resolution: s.controller_connected
                && s.remote_display_modes.supported
                && !s.remote_display_modes.modes.is_empty(),
            update: update.update_available || update.downloading || update.verifying,
            downloads: s.controller_connected || s.host_running || s.last_received_file.is_some(),
            status: !matches!(s.status_text.trim(), "" | "就绪"),
        }
    }

    pub fn pairing(self) -> bool {
        !self.connected && !self.reconnecting && !self.connecting
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Metrics {
    pub dpi: i32,
    pub width: i32,
    pub height: i32,
}

impl Metrics {
    pub fn fit(width: i32, height: i32, dpi: i32, min: (i32, i32)) -> Self {
        // Also fit work areas smaller than the nominal minimum, e.g. a 720p TV at 150%.
        let dpi = dpi
            .max(96)
            .min(width * 96 / min.0)
            .min(height * 96 / min.1)
            .max(1);
        Self {
            dpi,
            width: (width * 96 / dpi).max(min.0),
            height: (height * 96 / dpi).max(min.1),
        }
    }

    pub fn px(self, value: i32) -> i32 {
        (value * self.dpi + 48) / 96
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Cards {
    pub left: i32,
    pub right: i32,
    pub width: i32,
    pub top: i32,
    pub bottom: i32,
    pub hero: i32,
    pub qr_top: i32,
    pub qr_size: i32,
}

impl Cards {
    pub fn new(m: Metrics, mode: HomeMode) -> Self {
        let width = ((m.width - 56) / 2).min(562);
        let left = m.width / 2 - width - 8;
        let right = m.width / 2 + 8;
        let top = 66;
        let bottom = m.height - if mode.status { 38 } else { 20 };
        let body = top + 56;
        let hero = body + (bottom - body - 196) / 2;
        let available = body + if mode.peer { 46 } else { 0 };
        let qr_size = (bottom - available - 164).min(226);
        let qr_top = available + (bottom - available - qr_size - 152) / 2;
        Self {
            left,
            right,
            width,
            top,
            bottom,
            hero,
            qr_top,
            qr_size,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{KnownHostView, WinActiveSessionView};

    #[test]
    fn home_only_exposes_actions_that_make_sense_for_the_current_session() {
        let mut s = UiSnapshot::default();
        assert_eq!(HomeMode::from_snapshot(&s), HomeMode::default());
        s.known_hosts.push(KnownHostView::default());
        s.active_host_sessions.push(WinActiveSessionView::default());
        s.remote_display_scale.supported = true;
        s.remote_display_scale.supported_scales_pct.push(150);
        let idle = HomeMode::from_snapshot(&s);
        assert!(idle.pairing() && idle.saved && !idle.peer && !idle.show_scale);
        s.controller_connecting = true;
        assert!(!HomeMode::from_snapshot(&s).pairing());
        s.controller_connecting = false;
        s.reconnecting = true;
        assert!(!HomeMode::from_snapshot(&s).pairing());
        s.reconnecting = false;
        s.controller_connected = true;
        s.host_running = true;
        let both = HomeMode::from_snapshot(&s);
        assert!(!both.pairing() && both.sharing && both.peer && both.show_scale && both.downloads);
        assert!(!both.show_resolution);
    }

    #[test]
    fn preview_hides_the_secret_and_disappears_at_expiry() {
        let mut s = UiSnapshot {
            current_ticket: "nnr1:secret123456".into(),
            ticket_expires_at: 1234,
            host_running: true,
            ..Default::default()
        };
        let preview = code_preview(&s, 994).unwrap();
        assert!(!preview.contains("secret"));
        assert!(preview.contains("123456") && preview.ends_with("04:00"));
        assert!(code_preview(&s, 1234).is_none());
        s.host_running = false;
        assert!(code_preview(&s, 994).is_none());
    }

    #[test]
    fn cards_fit_on_small_screens_and_at_fractional_scaling() {
        let settings = Metrics::fit(1068, 723, 144, SETTINGS_SIZE);
        assert_eq!(settings.width, SETTINGS_SIZE.0);
        for (width, height, dpi) in [
            (HOME_SIZE.0, HOME_SIZE.1, 96),
            (824, 532, 96),
            (1600, 864, 144),
            (1180, 642, 144),
            (1024, 660, 168),
            (1900, 1100, 192),
            (3040, 1440, 120),
        ] {
            let m = Metrics::fit(width, height, dpi, HOME_MIN);
            for peer in [false, true] {
                for status in [false, true] {
                    let mode = HomeMode {
                        peer,
                        status,
                        ..HomeMode::default()
                    };
                    let c = Cards::new(m, mode);
                    assert!(c.left >= 20 && c.width >= 384);
                    assert_eq!(c.right - c.left - c.width, 16);
                    assert!(m.px(c.right + c.width) <= width);
                    assert!(m.px(c.bottom + if status { 38 } else { 20 }) <= height);
                    assert!(c.hero > c.top + 56 && c.hero + 196 < c.bottom);
                    assert!(c.qr_top >= c.top + 56 + if peer { 46 } else { 0 });
                    assert!(c.qr_size >= 160 && c.qr_top + c.qr_size + 152 <= c.bottom);
                }
            }
        }
    }
}
