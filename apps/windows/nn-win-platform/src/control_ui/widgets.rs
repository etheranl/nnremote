//! Native widget creation and placement for the control centre and the preferences window.
use super::*;
use windows::Win32::System::SystemServices::{
    SS_CENTER, SS_ENDELLIPSIS, SS_NOPREFIX, SS_OWNERDRAW,
};
use windows::Win32::UI::Controls::{EM_SETCUEBANNER, EM_SETMARGINS};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_OWNERDRAW, CB_SETDROPPEDWIDTH, EC_LEFTMARGIN, LBS_HASSTRINGS, LBS_NOINTEGRALHEIGHT,
    LBS_OWNERDRAWFIXED, LB_ADDSTRING, LB_GETCOUNT, LB_GETITEMHEIGHT, LB_GETTEXT, LB_GETTEXTLEN,
    LB_GETTOPINDEX, LB_RESETCONTENT, LB_SETCURSEL, LB_SETITEMHEIGHT, LB_SETTOPINDEX, WINDOW_STYLE,
    WM_SETREDRAW, WS_CLIPSIBLINGS,
};

struct Factory(HWND);

impl Factory {
    unsafe fn child(&self, class: &str, style: u32, id: usize) -> HWND {
        let class = to_wide_z(class);
        CreateWindowExW(
            Default::default(),
            PCWSTR(class.as_ptr()),
            PCWSTR::null(),
            WINDOW_STYLE(WS_CHILD.0 | WS_CLIPSIBLINGS.0 | style),
            0,
            0,
            0,
            0,
            Some(self.0),
            Some(HMENU(id as *mut c_void)),
            None,
            None,
        )
        .unwrap_or_default()
    }
    unsafe fn text(&self) -> HWND {
        self.child("STATIC", SS_NOPREFIX.0, 0)
    }
    unsafe fn center(&self) -> HWND {
        self.child("STATIC", SS_NOPREFIX.0 | SS_CENTER.0, 0)
    }
    unsafe fn line(&self) -> HWND {
        self.child("STATIC", SS_NOPREFIX.0 | SS_ENDELLIPSIS.0, 0)
    }
    unsafe fn button(&self, id: usize) -> HWND {
        let ctrl = self.child("BUTTON", WS_TABSTOP.0 | BS_OWNERDRAW as u32, id);
        style::install_owner_draw_subclass(ctrl);
        ctrl
    }
    unsafe fn check(&self, id: usize) -> HWND {
        let ctrl = self.child("BUTTON", WS_TABSTOP.0 | BS_OWNERDRAW as u32, id);
        style::install_toggle_subclass(ctrl, false);
        ctrl
    }
    unsafe fn edit(&self, id: usize, read_only: bool) -> HWND {
        let mut style = WS_TABSTOP.0 | ES_AUTOHSCROLL as u32;
        if read_only {
            style |= ES_READONLY as u32;
        }
        if id != ID_CTRL_TICKET_EDIT {
            style |= WS_BORDER.0;
        }
        let ctrl = self.child("EDIT", style, id);
        let _ = SendMessageW(
            ctrl,
            EM_SETMARGINS,
            Some(WPARAM(EC_LEFTMARGIN as usize)),
            Some(LPARAM(4)),
        );
        ctrl
    }
    unsafe fn list(&self, id: usize) -> HWND {
        let ctrl = self.child(
            "LISTBOX",
            WS_TABSTOP.0
                | WS_VSCROLL.0
                | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_HASSTRINGS | LBS_OWNERDRAWFIXED) as u32,
            id,
        );
        style::install_listbox_subclass(ctrl, false);
        ctrl
    }
    unsafe fn combo(&self, id: usize) -> HWND {
        let ctrl = self.child(
            "COMBOBOX",
            WS_TABSTOP.0 | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32,
            id,
        );
        style::install_combo_subclass(ctrl, false);
        ctrl
    }
}

pub(super) unsafe fn check(ctrl: HWND, value: bool) {
    let _ = SendMessageW(ctrl, BM_SETCHECK, Some(WPARAM(value as usize)), None);
}

pub(super) unsafe fn placeholder(w: &ControlWidgets, lang: WinLang) {
    let hint = to_wide_z(i18n::t(lang, "ctrl.placeholder"));
    let _ = SendMessageW(
        w.ctrl_ticket_edit,
        EM_SETCUEBANNER,
        Some(WPARAM(1)),
        Some(LPARAM(hint.as_ptr() as isize)),
    );
    update_ticket_actions(w, lang);
}

pub(super) unsafe fn update_ticket_actions(w: &ControlWidgets, lang: WinLang) {
    let empty = get_edit_text(w.ctrl_ticket_edit).trim().is_empty();
    set_enabled(w.ctrl_connect_btn, !empty);
    set_text(
        w.ctrl_paste_btn,
        i18n::t(lang, if empty { "ctrl.paste" } else { "ctrl.clear" }),
    );
}

pub(super) unsafe fn row_at(list: HWND, index: usize) -> String {
    let len = SendMessageW(list, LB_GETTEXTLEN, Some(WPARAM(index)), None).0;
    if len < 0 {
        return String::new();
    }
    let mut text = vec![0u16; len as usize + 1];
    let _ = SendMessageW(
        list,
        LB_GETTEXT,
        Some(WPARAM(index)),
        Some(LPARAM(text.as_mut_ptr() as isize)),
    );
    String::from_utf16_lossy(&text[..len as usize])
}

unsafe fn row_height(list: HWND, m: Metrics, height: i32) {
    let target = m.px(height);
    let cur = SendMessageW(list, LB_GETITEMHEIGHT, Some(WPARAM(0)), None).0 as i32;
    if cur != target {
        let _ = SendMessageW(list, LB_SETITEMHEIGHT, None, Some(LPARAM(target as isize)));
    }
}

// Live path/bitrate updates arrive frequently. A list must retain keyboard selection and
// scroll position when only telemetry changes. Never select another device after removal.
pub(super) unsafe fn sync_rows(list: HWND, rows: Vec<String>) {
    let count = SendMessageW(list, LB_GETCOUNT, None, None).0.max(0) as usize;
    if count == rows.len()
        && rows
            .iter()
            .enumerate()
            .all(|(i, row)| row_at(list, i) == *row)
    {
        return;
    }
    let selected = SendMessageW(list, LB_GETCURSEL, None, None).0;
    let previous = (selected >= 0).then(|| row_at(list, selected as usize));
    let top = SendMessageW(list, LB_GETTOPINDEX, None, None);
    // WM_SETREDRAW toggles WS_VISIBLE. Do not apply it to a hidden page.
    let visible = windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(list).as_bool();
    if visible {
        let _ = SendMessageW(list, WM_SETREDRAW, Some(WPARAM(0)), None);
    }
    let _ = SendMessageW(list, LB_RESETCONTENT, None, None);
    for (i, row) in rows.iter().enumerate() {
        let wide = to_wide_z(row);
        let _ = SendMessageW(
            list,
            LB_ADDSTRING,
            None,
            Some(LPARAM(wide.as_ptr() as isize)),
        );
        if previous.as_ref() == Some(row) {
            let _ = SendMessageW(list, LB_SETCURSEL, Some(WPARAM(i)), None);
        }
    }
    if top.0 > 0 && top.0 < rows.len() as isize {
        let _ = SendMessageW(list, LB_SETTOPINDEX, Some(WPARAM(top.0 as usize)), None);
    }
    if visible {
        let _ = SendMessageW(list, WM_SETREDRAW, Some(WPARAM(1)), None);
        let _ = InvalidateRect(Some(list), None, true);
    }
}

pub(super) unsafe fn build_main_layout(hwnd: HWND) -> ControlWidgets {
    let f = Factory(hwnd);
    let w = ControlWidgets {
        brand_title: f.text(),
        policy_badge: f.line(),
        update_action_btn: f.button(ID_UPDATE_ACTION_BTN),
        open_downloads_btn: f.button(ID_OPEN_DOWNLOADS_BTN),
        open_settings_btn: f.button(ID_OPEN_SETTINGS_BTN),

        host_header: f.line(),
        host_state_lbl: {
            let ctrl = f.child("STATIC", SS_OWNERDRAW.0, ID_HOST_STATE);
            style::install_owner_draw_subclass(ctrl);
            ctrl
        },
        host_title: f.center(),
        host_intro: f.center(),
        host_toggle_btn: f.button(ID_HOST_TOGGLE_BTN),
        host_copy_btn: f.button(ID_HOST_COPY_TICKET_BTN),
        host_reissue_btn: f.button(ID_HOST_REISSUE_BTN),
        host_readonly_check: f.check(ID_HOST_READONLY_CHECK),
        host_qr_lbl: f.center(),
        host_ticket_preview: f.center(),
        host_nat_label: f.center(),
        host_active_peer_lbl: f.text(),
        host_kick_peer_btn: f.button(ID_HOST_KICK_PEER_BTN),

        ctrl_header: f.line(),
        ctrl_disconnect_btn: f.button(ID_CTRL_DISCONNECT_BTN),
        ctrl_ticket_edit: f.edit(ID_CTRL_TICKET_EDIT, false),
        ctrl_paste_btn: f.button(ID_CTRL_PASTE_BTN),
        ctrl_connect_btn: f.button(ID_CTRL_CONNECT_BTN),
        ctrl_path_label: f.text(),
        ctrl_intro: f.text(),
        ctrl_hint: f.text(),
        ctrl_saved_lbl: f.text(),
        ctrl_saved_list: f.list(ID_CTRL_SAVED_LIST),
        ctrl_reconnect_btn: f.button(ID_CTRL_RECONNECT_BTN),
        ctrl_send_file_btn: f.button(ID_CTRL_SEND_FILE_BTN),
        ctrl_scale_lbl: f.text(),
        ctrl_scale_combo: f.combo(ID_CTRL_SCALE_COMBO),
        ctrl_win_lbl: f.text(),
        ctrl_win_list: f.list(ID_CTRL_WIN_LIST),
        ctrl_open_display_btn: f.button(ID_CTRL_OPEN_DISPLAY_BTN),
        ctrl_open_win_btn: f.button(ID_CTRL_OPEN_WIN_BTN),
        ctrl_refresh_win_btn: f.button(ID_CTRL_REFRESH_WIN_BTN),
        ctrl_res_combo: f.combo(ID_CTRL_RES_COMBO),
        status_label: f.line(),
    };
    set_text(w.brand_title, "NNRemote");
    w
}

pub(super) fn connect_width(lang: WinLang) -> i32 {
    match lang {
        WinLang::ZhCn => 62,
        WinLang::Fr => 106,
        _ => 88,
    }
}

pub(super) unsafe fn layout_home(hwnd: HWND, s: &mut ControlWndState) {
    let (Some(w), Some(m)) = (&s.widgets, style::metrics(hwnd, HOME_MIN)) else {
        return;
    };
    s.metrics = m;
    s.fonts.refresh(m, s.lang);
    let f = &s.fonts;
    let mode = s.mode;
    let c = Cards::new(m, mode);
    let mut batch = style::LayoutBatch::new(hwnd, 40);
    let mut put = |ctrl, visible, slot, font| m.place(&mut batch, ctrl, visible, slot, font);
    let end = c.right + c.width;
    let gear = if s.lang == WinLang::ZhCn { 78 } else { 112 };
    let mut x = end - gear;
    put(w.open_settings_btn, true, (x, 11, gear, 32), f.small);
    let dl_width = if s.lang == WinLang::Fr { 142 } else { 110 };
    if mode.downloads {
        x -= dl_width + 10;
    }
    put(
        w.open_downloads_btn,
        mode.downloads,
        (x, 11, dl_width, 32),
        f.small,
    );
    if mode.update {
        x -= 178;
    }
    put(w.update_action_btn, mode.update, (x, 11, 168, 32), f.small);
    put(w.brand_title, false, (c.left + 30, 17, 112, 22), f.title);
    put(
        w.policy_badge,
        s.custom_policy && x - c.left > 340,
        (c.left + 155, 19, x - c.left - 165, 20),
        f.small,
    );
    put(
        w.status_label,
        mode.status,
        (c.left + 4, c.bottom + 10, end - c.left - 8, 21),
        f.small,
    );

    let active = mode.sharing;
    let pairing_code = active && !mode.expired;
    let center = c.left + c.width / 2;
    let l = c.left + 20;
    let r = c.right + 20;
    let top = c.top;
    let width = c.width - 40;
    let z = s.lang == WinLang::ZhCn;
    let badge = if z { 58 } else { 74 };
    let stop = match s.lang {
        WinLang::ZhCn | WinLang::Fr => 84,
        WinLang::Ru => 94,
        _ => 106,
    };
    let header = width - 30 - badge - if active { stop + 8 } else { 0 };
    put(w.host_header, true, (l + 28, top + 17, header, 24), f.title);
    put(
        w.host_state_lbl,
        true,
        (
            l + width - badge - if active { stop + 6 } else { 0 },
            top + 16,
            badge,
            24,
        ),
        f.small,
    );
    put(
        w.host_title,
        !pairing_code,
        (l, c.hero + 80, width, 24),
        f.title,
    );
    let hint = if z { 286 } else { width.min(326) };
    put(
        w.host_intro,
        !pairing_code,
        (center - hint / 2, c.hero + 108, hint, 49),
        f.small,
    );
    let start_width = match s.lang {
        WinLang::ZhCn => 138,
        WinLang::Fr => 202,
        _ => 166,
    };
    if active {
        put(
            w.host_toggle_btn,
            true,
            (l + width - stop, top + 13, stop, 30),
            f.small,
        );
    } else {
        put(
            w.host_toggle_btn,
            true,
            (center - start_width / 2, c.hero + 158, start_width, 38),
            f.label,
        );
    }
    let kick = if z { 90 } else { 124 };
    put(
        w.host_active_peer_lbl,
        mode.peer,
        (l, top + 63, width - kick - 8, 38),
        f.small,
    );
    put(
        w.host_kick_peer_btn,
        mode.peer,
        (l + width - kick, top + 65, kick, 32),
        f.small,
    );
    let y = c.qr_top + c.qr_size;
    put(w.host_qr_lbl, pairing_code, (l, y + 7, width, 20), f.small);
    put(
        w.host_ticket_preview,
        pairing_code,
        (l, y + 32, width, 23),
        f.small,
    );
    let copy = if z {
        122
    } else {
        (width - 245).clamp(104, 124)
    };
    let renew = if z { 94 } else { 92 };
    put(
        w.host_copy_btn,
        pairing_code,
        (l, y + 65, copy, 34),
        f.label,
    );
    if mode.expired {
        put(
            w.host_reissue_btn,
            true,
            (center - 80, c.hero + 158, 160, 38),
            f.label,
        );
        put(
            w.host_readonly_check,
            true,
            (center - 58, c.hero + 202, 130, 32),
            f.small,
        );
    } else {
        put(
            w.host_reissue_btn,
            active,
            (l + copy + 8, y + 65, renew, 34),
            f.small,
        );
        put(
            w.host_readonly_check,
            active,
            (l + copy + renew + 18, y + 65, width - copy - renew - 18, 34),
            f.small,
        );
    }
    put(
        w.host_nat_label,
        pairing_code,
        (l, y + 107, width, 42),
        f.small,
    );

    let pairing = mode.pairing();
    let disconnect = if z { 64 } else { 118 };
    put(
        w.ctrl_header,
        true,
        (
            r + 28,
            top + 17,
            width - 28 - if pairing { 0 } else { disconnect + 6 },
            24,
        ),
        f.title,
    );
    put(
        w.ctrl_disconnect_btn,
        !pairing && !mode.connecting,
        (r + width - disconnect, top + 13, disconnect, 30),
        f.small,
    );
    let connect = connect_width(s.lang);
    let paste = if z { 45 } else { 69 };
    let field = width - connect - 8;
    put(
        w.ctrl_ticket_edit,
        pairing,
        (r + 9, top + 80, field - paste - 23, 20),
        f.small,
    );
    put(
        w.ctrl_paste_btn,
        pairing,
        (r + field - paste - 8, top + 77, paste, 24),
        f.small,
    );
    put(
        w.ctrl_connect_btn,
        pairing,
        (r + width - connect, top + 70, connect, 38),
        f.label,
    );
    put(
        w.ctrl_intro,
        pairing && !mode.saved,
        (r, top + 127, width, 23),
        f.label,
    );
    put(
        w.ctrl_hint,
        pairing && !mode.saved,
        (r, top + 152, width, 60),
        f.small,
    );
    let saved = pairing && mode.saved;
    put(w.ctrl_saved_lbl, saved, (r, top + 130, width, 24), f.label);
    put(
        w.ctrl_saved_list,
        saved,
        (r, top + 163, width, c.bottom - top - 233),
        f.body,
    );
    if saved {
        row_height(w.ctrl_saved_list, m, 56);
    }
    put(
        w.ctrl_reconnect_btn,
        saved,
        (r, c.bottom - 54, width, 35),
        f.label,
    );

    let online = mode.connected;
    put(
        w.ctrl_path_label,
        !pairing,
        (r, top + 70, width, 51),
        f.small,
    );
    let half = (width - 10) / 2;
    put(
        w.ctrl_open_display_btn,
        online,
        (r, top + 127, half, 36),
        f.label,
    );
    put(
        w.ctrl_send_file_btn,
        online,
        (r + half + 10, top + 127, half, 36),
        f.body,
    );
    let advanced = mode.show_scale || mode.show_resolution;
    let res_width = if mode.show_scale { half } else { width };
    put(
        w.ctrl_res_combo,
        mode.show_resolution,
        (r, top + 179, res_width, 270),
        f.small,
    );
    let scale_left = if mode.show_resolution {
        r + half + 10
    } else {
        r
    };
    let scale_label = if z { 45 } else { 68 };
    put(
        w.ctrl_scale_lbl,
        mode.show_scale,
        (scale_left, top + 182, scale_label, 21),
        f.small,
    );
    put(
        w.ctrl_scale_combo,
        mode.show_scale,
        (
            scale_left + scale_label,
            top + 179,
            r + width - scale_left - scale_label,
            210,
        ),
        f.small,
    );
    for combo in [w.ctrl_scale_combo, w.ctrl_res_combo] {
        let _ = SendMessageW(
            combo,
            CB_SETDROPPEDWIDTH,
            Some(WPARAM(m.px(236) as usize)),
            None,
        );
    }
    let wins = top + if advanced { 224 } else { 184 };
    put(w.ctrl_win_lbl, online, (r, wins, width - 120, 23), f.label);
    put(
        w.ctrl_refresh_win_btn,
        online,
        (r + width - 108, wins - 6, 108, 30),
        f.small,
    );
    put(
        w.ctrl_win_list,
        online,
        (r, wins + 33, width, c.bottom - wins - 105),
        f.body,
    );
    if online {
        row_height(w.ctrl_win_list, m, 45);
    }
    put(
        w.ctrl_open_win_btn,
        online,
        (r, c.bottom - 54, width, 35),
        f.label,
    );
    batch.finish();
    let _ = InvalidateRect(Some(hwnd), None, false);
}

pub(super) const PAGES: [&str; 5] = [
    "settings.general",
    "settings.network",
    "settings.display",
    "settings.security",
    "settings.updates",
];

pub(super) unsafe fn build_settings_layout(hwnd: HWND, prefs: &SharedPrefs) -> SettingsWidgets {
    let f = Factory(hwnd);
    let w = SettingsWidgets {
        tabs: std::array::from_fn(|i| f.button(ID_PAGE_FIRST + i)),
        title: f.text(),
        lang_lbl: f.text(),
        lang_combo: f.combo(ID_SET_LANG_COMBO),
        autologin_check: f.check(ID_SET_AUTOLOGIN_CHECK),
        clipboard_check: f.check(ID_SET_CLIPBOARD_CHECK),
        audio_check: f.check(ID_SET_AUDIO_CHECK),
        auto_reconnect_check: f.check(ID_SET_AUTO_RECONNECT_CHECK),
        downloads: f.button(ID_SET_DOWNLOADS),
        policy_lbl: f.text(),
        policy_combo: f.combo(ID_SET_POLICY_COMBO),
        relay_lbl: f.text(),
        relay_edit: f.edit(ID_SET_RELAY_EDIT, false),
        port_lbl: f.text(),
        port_edit: f.edit(ID_SET_PORT_EDIT, false),
        network_hint: f.text(),
        res_mode_lbl: f.text(),
        res_mode_combo: f.combo(ID_SET_RES_MODE_COMBO),
        view_mode_lbl: f.text(),
        view_mode_combo: f.combo(ID_SET_VIEW_MODE_COMBO),
        fps_lbl: f.text(),
        fps_combo: f.combo(ID_SET_FPS_COMBO),
        bitrate_lbl: f.text(),
        bitrate_combo: f.combo(ID_SET_BITRATE_COMBO),
        hud_mode_lbl: f.text(),
        hud_mode_combo: f.combo(ID_SET_HUD_MODE_COMBO),
        cursor: f.check(ID_SET_CURSOR),
        restore_disp_check: f.check(ID_SET_RESTORE_DISP_CHECK),
        readonly: f.check(ID_SET_READONLY),
        uac_svc_btn: f.button(ID_SET_UAC_SERVICE_BTN),
        host_id_lbl: f.text(),
        host_id_edit: f.edit(ID_SET_HOST_ID_EDIT, true),
        host_auth_lbl: f.text(),
        host_auth_list: f.list(ID_SET_HOST_AUTH_LIST),
        host_revoke_btn: f.button(ID_SET_HOST_REVOKE_BTN),
        host_refresh_win_btn: f.button(ID_SET_HOST_REFRESH_WIN_BTN),
        auto_update_check: f.check(ID_SET_AUTO_UPDATE_CHECK),
        check_update_btn: f.button(ID_SET_CHECK_UPDATE_BTN),
        update_status_lbl: f.text(),
    };
    set_text(w.port_edit, &prefs.udp_port.to_string());
    set_text(w.relay_edit, &prefs.relay_url);
    for (ctrl, checked) in [
        (w.clipboard_check, prefs.clipboard_sync),
        (w.audio_check, prefs.audio_enabled),
        (w.auto_reconnect_check, prefs.auto_reconnect),
        (w.autologin_check, prefs.autologin),
        (w.restore_disp_check, prefs.restore_display_on_disconnect),
        (w.cursor, prefs.show_remote_cursor),
        (w.readonly, prefs.read_only),
        (w.auto_update_check, prefs.auto_check_updates),
    ] {
        check(ctrl, checked);
    }
    refill_combo(
        w.fps_combo,
        &["30 fps", "60 fps", "120 fps", "144 fps"],
        prefs.fps_index(),
    );
    apply_language_to_settings(hwnd, &w, prefs);
    w
}

pub(super) unsafe fn layout_settings(hwnd: HWND, s: &mut SettingsWndState) {
    let (Some(w), Some(m)) = (&s.widgets, style::metrics(hwnd, SETTINGS_SIZE)) else {
        return;
    };
    let prefs = s.prefs.lock().unwrap_or_else(|e| e.into_inner()).clone();
    s.metrics = m;
    s.fonts.refresh(m, prefs.lang);
    let f = &s.fonts;
    let page = s.page;
    set_text(w.title, i18n::t(prefs.lang, PAGES[page]));
    let mut batch = style::LayoutBatch::new(hwnd, 42);
    for (i, button) in w.tabs.iter().enumerate() {
        m.place(
            &mut batch,
            *button,
            true,
            (16, 34 + 46 * i as i32, 154, 38),
            if page == i { f.label } else { f.body },
        );
    }
    let x = 208;
    let width = m.width - x - 40;
    m.place(&mut batch, w.title, true, (x, 40, width, 28), f.title);
    let mut put = |ctrl, p, slot, font| m.place(&mut batch, ctrl, page == p, slot, font);
    put(w.lang_lbl, 0, (x, 90, 190, 24), f.body);
    put(w.lang_combo, 0, (x + 194, 86, width - 194, 200), f.body);
    for (index, ctrl) in [
        w.autologin_check,
        w.clipboard_check,
        w.audio_check,
        w.auto_reconnect_check,
    ]
    .iter()
    .enumerate()
    {
        put(*ctrl, 0, (x, 137 + 48 * index as i32, width, 30), f.body);
    }
    put(w.downloads, 0, (x, 345, 220, 36), f.body);
    let custom = prefs.policy == WinPolicyKind::AllowSelfHostedWan;
    put(w.policy_lbl, 1, (x, 90, width, 22), f.body);
    put(w.policy_combo, 1, (x, 116, width, 230), f.body);
    m.place(
        &mut batch,
        w.relay_lbl,
        page == 1 && custom,
        (x, 168, width, 22),
        f.body,
    );
    m.place(
        &mut batch,
        w.relay_edit,
        page == 1 && custom,
        (x, 194, width, 26),
        f.body,
    );
    let mut put = |ctrl, p, slot, font| m.place(&mut batch, ctrl, page == p, slot, font);
    let y = if custom { 250 } else { 176 };
    put(w.port_lbl, 1, (x, y, width, 22), f.body);
    put(w.port_edit, 1, (x, y + 26, 154, 26), f.body);
    put(w.network_hint, 1, (x, y + 66, width, 152), f.small);
    for (i, (label, combo)) in [
        (w.res_mode_lbl, w.res_mode_combo),
        (w.view_mode_lbl, w.view_mode_combo),
        (w.fps_lbl, w.fps_combo),
        (w.bitrate_lbl, w.bitrate_combo),
        (w.hud_mode_lbl, w.hud_mode_combo),
    ]
    .iter()
    .enumerate()
    {
        let y = 86 + 49 * i as i32;
        put(*label, 2, (x, y + 4, 189, 30), f.body);
        put(*combo, 2, (x + 194, y, width - 194, 196), f.body);
    }
    put(w.cursor, 2, (x, 339, width, 30), f.body);
    put(w.restore_disp_check, 2, (x, 384, width, 35), f.body);
    put(w.readonly, 3, (x, 78, width, 30), f.body);
    put(w.host_id_lbl, 3, (x, 126, width, 21), f.body);
    put(w.host_id_edit, 3, (x, 151, width, 25), f.small);
    put(w.host_auth_lbl, 3, (x, 197, width, 21), f.body);
    put(w.host_auth_list, 3, (x, 223, width, 103), f.body);
    if page == 3 {
        row_height(w.host_auth_list, m, 46);
    }
    let half = (width - 12) / 2;
    put(w.host_revoke_btn, 3, (x, 339, half, 34), f.small);
    put(
        w.host_refresh_win_btn,
        3,
        (x + half + 12, 339, half, 34),
        f.small,
    );
    put(w.uac_svc_btn, 3, (x, 396, width, 35), f.body);
    put(w.auto_update_check, 4, (x, 92, width, 32), f.body);
    put(w.check_update_btn, 4, (x, 152, 248, 36), f.label);
    put(w.update_status_lbl, 4, (x, 212, width, 164), f.body);
    batch.finish();
    let _ = InvalidateRect(Some(hwnd), None, false);
}
