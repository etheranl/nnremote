//! Windows 开机自启、无人值守提权服务（Winlogon/UAC 桌面切换）、文件选择框与系统壳操作。

use std::mem::size_of;
use std::process::Command;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, OpenInputDesktop, SetThreadDesktop, DESKTOP_ACCESS_FLAGS,
    DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, DESKTOP_SWITCHDESKTOP, DESKTOP_WRITEOBJECTS,
};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;
use windows_core::{PCWSTR, PWSTR};

const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE_NAME: &str = "NNRemote";
const SERVICE_TASK_NAME: &str = "NNRemoteUnattendedService";

fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 在管理员 / SYSTEM 权限下将当前输入线程自动切换至活跃桌面（含锁屏 `Winlogon` 与 UAC 确认桌面）。
pub fn sync_thread_to_active_input_desktop() {
    unsafe {
        let access = DESKTOP_ACCESS_FLAGS(
            DESKTOP_READOBJECTS.0 | DESKTOP_WRITEOBJECTS.0 | DESKTOP_SWITCHDESKTOP.0,
        );
        if let Ok(desk) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, access) {
            let _ = SetThreadDesktop(desk);
            let _ = CloseDesktop(desk);
        }
    }
}

/// 查询当前用户登录自启（`HKCU\...\Run`）是否已启用。
pub fn is_login_autostart_enabled() -> bool {
    unsafe {
        let subkey = to_wide_z(RUN_SUBKEY);
        let val_name = to_wide_z(RUN_VALUE_NAME);
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let exists = RegQueryValueExW(
            hkey,
            PCWSTR(val_name.as_ptr()),
            None,
            None,
            None,
            None,
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        exists
    }
}

/// 开启或关闭当前用户开机自启（启动时附带 `--minimized` 静默驻留系统托盘）。
pub fn set_login_autostart_enabled(enabled: bool) -> bool {
    unsafe {
        let subkey = to_wide_z(RUN_SUBKEY);
        let val_name = to_wide_z(RUN_VALUE_NAME);
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_WRITE,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let ok = if enabled {
            let exe = std::env::current_exe()
                .ok()
                .and_then(|p| p.to_str().map(ToOwned::to_owned))
                .unwrap_or_else(|| "NNRemote.exe".into());
            let cmd = format!("\"{exe}\" --minimized");
            let wide = to_wide_z(&cmd);
            let bytes =
                std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            RegSetValueExW(
                hkey,
                PCWSTR(val_name.as_ptr()),
                None,
                REG_SZ,
                Some(bytes),
            )
            .is_ok()
        } else {
            let _ = RegDeleteValueW(hkey, PCWSTR(val_name.as_ptr()));
            true
        };
        let _ = RegCloseKey(hkey);
        ok
    }
}

/// 通过 UAC 提权启动自身执行 `--install-service`（注册开机 SYSTEM 最高权限无人值守任务，支持锁屏与 UAC 穿透）。
pub fn request_elevated_service_install() {
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| "NNRemote.exe".into());
    let op = to_wide_z("runas");
    let file = to_wide_z(&exe);
    let params = to_wide_z("--install-service");
    unsafe {
        let _ = ShellExecuteW(
            None,
            PCWSTR(op.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR(params.as_ptr()),
            PCWSTR::null(),
            SW_SHOW,
        );
    }
}

/// 实际执行 SYSTEM 无人值守任务注册（由 `--install-service` 提权进程调用）。
pub fn execute_install_service_cli() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("获取路径失败: {e}"))?;
    let exe_str = exe.to_string_lossy();
    let tr = format!("\"{exe_str}\" --minimized --service-host");
    let status = Command::new("schtasks")
        .args([
            "/Create",
            "/TN",
            SERVICE_TASK_NAME,
            "/SC",
            "ONSTART",
            "/RU",
            "SYSTEM",
            "/RL",
            "HIGHEST",
            "/TR",
            &tr,
            "/F",
        ])
        .status()
        .map_err(|e| format!("调用 schtasks 失败: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("schtasks 退出码: {:?}", status.code()))
    }
}

/// 卸载 SYSTEM 无人值守任务（由 `--uninstall-service` 调用）。
pub fn execute_uninstall_service_cli() -> Result<(), String> {
    let status = Command::new("schtasks")
        .args(["/Delete", "/TN", SERVICE_TASK_NAME, "/F"])
        .status()
        .map_err(|e| format!("调用 schtasks 失败: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("schtasks 删除退出码: {:?}", status.code()))
    }
}

/// 打开原生 Win32 文件选择对话框，返回所选文件绝对路径。
pub fn pick_file_dialog(owner: HWND) -> Option<String> {
    let mut file_buf = vec![0u16; 4096];
    let filter: Vec<u16> = "All Files (*.*)\0*.*\0\0".encode_utf16().collect();
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    let ok = unsafe { GetOpenFileNameW(&mut ofn).as_bool() };
    if !ok {
        return None;
    }
    let end = file_buf.iter().position(|&c| c == 0).unwrap_or(0);
    if end == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&file_buf[..end]))
}

/// 用系统默认程序打开网页链接或本地文件夹（如下载目录、GitHub Release 页）。
pub fn open_url_or_path(target: &str) {
    let op = to_wide_z("open");
    let dst = to_wide_z(target);
    unsafe {
        let _ = ShellExecuteW(
            None,
            PCWSTR(op.as_ptr()),
            PCWSTR(dst.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOW,
        );
    }
}
