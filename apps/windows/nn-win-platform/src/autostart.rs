//! Windows 开机自启、无人值守提权服务（Winlogon/UAC 桌面切换）、文件选择框与系统壳操作。

use std::cell::Cell;
use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::process::Command;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetThreadDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop,
    DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, DESKTOP_WRITEOBJECTS, HDESK,
    UOI_NAME,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, OpenProcessToken, CREATE_NO_WINDOW,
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
const FIREWALL_RULE_NAME: &str = "NNRemote";

fn run_hidden_output(program: &str, args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
}

/// 检测当前 NNRemote 进程是否已处于管理员提权状态（`TokenElevated != 0`）。
/// 只有提权后，Windows UIPI 才允许 `SendInput` 操作 FlClash、任务管理器、管理员终端与安装包窗口。
pub fn is_process_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret_len: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elev as *mut TOKEN_ELEVATION).cast::<c_void>()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elev.TokenIsElevated != 0
    }
}

/// 检查交互式提权服务计划任务是否已注册。
pub fn is_unattended_service_installed() -> bool {
    run_hidden_output("schtasks", &["/Query", "/TN", SERVICE_TASK_NAME])
        .is_ok_and(|out| out.status.success())
}

/// 通过计划任务立即在当前登录桌面（Session 1）以管理员权限拉起 NNRemote。
pub fn launch_installed_service() -> bool {
    if !is_unattended_service_installed() {
        return false;
    }
    run_hidden_output("schtasks", &["/Run", "/TN", SERVICE_TASK_NAME])
        .is_ok_and(|out| out.status.success())
}

fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

thread_local! {
    static OWNED_THREAD_DESKTOP: Cell<isize> = const { Cell::new(0) };
}

unsafe fn desktop_name(desk: HDESK) -> Option<Vec<u16>> {
    let mut needed: u32 = 0;
    let _ = GetUserObjectInformationW(HANDLE(desk.0), UOI_NAME, None, 0, Some(&mut needed));
    if !(2..=512).contains(&needed) {
        return None;
    }
    let mut buf = vec![0u16; (needed as usize).div_ceil(2)];
    if GetUserObjectInformationW(
        HANDLE(desk.0),
        UOI_NAME,
        Some(buf.as_mut_ptr() as *mut c_void),
        needed,
        Some(&mut needed),
    )
    .is_ok()
    {
        while buf.last() == Some(&0) {
            buf.pop();
        }
        Some(buf)
    } else {
        None
    }
}

/// 在管理员 / SYSTEM 权限下仅当活跃输入桌面真正切换（如 `Default` ↔ `Winlogon`/UAC）时才切换当前线程桌面，
/// 杜绝每次输入重复 `SetThreadDesktop` + `CloseDesktop(ERROR_BUSY)` 造成的内核句柄泄漏与线程桌面抖动。
pub fn sync_thread_to_active_input_desktop() {
    unsafe {
        let access = DESKTOP_ACCESS_FLAGS(DESKTOP_READOBJECTS.0 | DESKTOP_WRITEOBJECTS.0);
        let Ok(input_desk) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, access) else {
            return;
        };
        if let Ok(cur_desk) = GetThreadDesktop(GetCurrentThreadId()) {
            if let (Some(cur_name), Some(in_name)) =
                (desktop_name(cur_desk), desktop_name(input_desk))
            {
                if cur_name == in_name {
                    let _ = CloseDesktop(input_desk);
                    return;
                }
            }
        }
        if SetThreadDesktop(input_desk).is_ok() {
            OWNED_THREAD_DESKTOP.with(|slot| {
                let prev = slot.replace(input_desk.0 as isize);
                if prev != 0 && prev != input_desk.0 as isize {
                    let _ = CloseDesktop(HDESK(prev as *mut c_void));
                }
            });
        } else {
            let _ = CloseDesktop(input_desk);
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
        let exists =
            RegQueryValueExW(hkey, PCWSTR(val_name.as_ptr()), None, None, None, None).is_ok();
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
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            RegSetValueExW(hkey, PCWSTR(val_name.as_ptr()), None, REG_SZ, Some(bytes)).is_ok()
        } else {
            let _ = RegDeleteValueW(hkey, PCWSTR(val_name.as_ptr()));
            true
        };
        let _ = RegCloseKey(hkey);
        ok
    }
}

/// 通过 UAC 提权启动自身执行 `--install-service --relaunch`：
/// 一次 UAC 确认即可同时完成：
/// 1) 清理 Windows 防火墙对 NNRemote.exe 的历史阻止规则并添加私有/域网络入站放行；
/// 2) 注册交互式 Session 1 管理员权限计划任务（开机自动提权免 UAC，支持 WGC/DXGI 采集与点击管理员窗口）；
/// 3) 立即切换为提权版进程运行（无需重启电脑）。
pub fn request_elevated_service_install() {
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| "NNRemote.exe".into());
    let op = to_wide_z("runas");
    let file = to_wide_z(&exe);
    let params = to_wide_z("--install-service --relaunch");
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

fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 8);
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn resolve_interactive_user_id() -> Option<String> {
    if let Ok(out) = run_hidden_output("whoami", &[]) {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    let user = std::env::var("USERNAME").ok()?;
    if let Ok(domain) = std::env::var("USERDOMAIN") {
        if !domain.trim().is_empty() {
            return Some(format!("{domain}\\{user}"));
        }
    }
    Some(user)
}

/// 生成交互式 Session 1 最高权限计划任务 XML：
/// - `LogonType=InteractiveToken` + `RunLevel=HighestAvailable`：运行在当前用户桌面会话（Session 1）并拥有管理员权限，
///   既能完整进行 WGC/DXGI 4K144 硬件采集和托盘显示，又能穿透 UIPI 操作 FlClash、任务管理器、管理员终端与安装包；
/// - 禁用 72 小时自动终止（`PT0S`）与笔记本电池停用策略。
pub fn build_interactive_elevated_task_xml(exe_path: &str, user_id: &str) -> String {
    let exe_xml = xml_escape(exe_path);
    let user_xml = xml_escape(user_id);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user_xml}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user_xml}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>false</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe_xml}</Command>
      <Arguments>--minimized --service-host</Arguments>
    </Exec>
  </Actions>
</Task>
"#
    )
}

/// 清理 Windows 防火墙针对当前 `NNRemote.exe` 的历史阻止/旧规则，并添加私有与域网络入站放行规则（局域网 + Tailscale 直连）。
pub fn ensure_firewall_allow_rule(exe_path: &str) {
    let prog_arg = format!("program={exe_path}");
    let name_arg = format!("name={FIREWALL_RULE_NAME}");
    let _ = run_hidden_output(
        "netsh",
        &[
            "advfirewall",
            "firewall",
            "delete",
            "rule",
            "name=all",
            &prog_arg,
        ],
    );
    let _ = run_hidden_output(
        "netsh",
        &[
            "advfirewall",
            "firewall",
            "add",
            "rule",
            &name_arg,
            "dir=in",
            "action=allow",
            &prog_arg,
            "enable=yes",
            "profile=private,domain",
        ],
    );
}

/// 实际执行一步到位提权配置（由安装包或 `--install-service` 提权进程调用）：
/// 1) 放行 Windows 防火墙入站（清理旧 Block 规则）；
/// 2) 注册 Session 1 交互式最高权限自启任务；
/// 3) 当 `relaunch = true` 时结束旧的非提权实例并立即拉起提权版被控端。
pub fn execute_install_service_cli(relaunch: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("获取路径失败: {e}"))?;
    let exe_str = exe.to_string_lossy().into_owned();

    // 1. 放行当前程序的 Windows 防火墙（Private/Domain，同时清除可能被首次弹窗误生成的 Block 规则）
    ensure_firewall_allow_rule(&exe_str);

    // 2. 注册交互式 Session 1 管理员计划任务（优先 XML 以关闭 72h 超时与电池限制）
    let mut created = false;
    if let Some(user_id) = resolve_interactive_user_id() {
        let xml = build_interactive_elevated_task_xml(&exe_str, &user_id);
        let xml_path = std::env::temp_dir()
            .join(format!("nnremote-service-task-{}.xml", std::process::id()));
        if std::fs::write(&xml_path, xml.as_bytes()).is_ok() {
            let xml_str = xml_path.to_string_lossy().into_owned();
            if let Ok(out) = run_hidden_output(
                "schtasks",
                &["/Create", "/TN", SERVICE_TASK_NAME, "/XML", &xml_str, "/F"],
            ) {
                created = out.status.success();
            }
            let _ = std::fs::remove_file(&xml_path);
        }
    }

    if !created {
        let tr = format!("\"{exe_str}\" --minimized --service-host");
        let out = run_hidden_output(
            "schtasks",
            &[
                "/Create",
                "/TN",
                SERVICE_TASK_NAME,
                "/SC",
                "ONLOGON",
                "/RL",
                "HIGHEST",
                "/IT",
                "/TR",
                &tr,
                "/F",
            ],
        )
        .map_err(|e| format!("调用 schtasks 失败: {e}"))?;
        if !out.status.success() {
            return Err(format!("schtasks 退出码: {:?}", out.status.code()));
        }
    }

    // 3. 如要求立即接管，关闭其他旧的普通权限实例并直接启动提权版 Session 1 实例
    if relaunch {
        let pid_filter = format!("PID ne {}", std::process::id());
        let _ = run_hidden_output(
            "taskkill",
            &["/F", "/FI", &pid_filter, "/IM", "NNRemote.exe"],
        );
        std::thread::sleep(std::time::Duration::from_millis(500));
        let _ = run_hidden_output("schtasks", &["/Run", "/TN", SERVICE_TASK_NAME]);
    }

    Ok(())
}

/// 卸载提权服务任务并清理防火墙规则（由 `--uninstall-service` 调用）。
pub fn execute_uninstall_service_cli() -> Result<(), String> {
    if let Ok(exe) = std::env::current_exe() {
        let prog_arg = format!("program={}", exe.to_string_lossy());
        let _ = run_hidden_output(
            "netsh",
            &[
                "advfirewall",
                "firewall",
                "delete",
                "rule",
                "name=all",
                &prog_arg,
            ],
        );
    }
    let out = run_hidden_output("schtasks", &["/Delete", "/TN", SERVICE_TASK_NAME, "/F"])
        .map_err(|e| format!("调用 schtasks 失败: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("schtasks 删除退出码: {:?}", out.status.code()))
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
