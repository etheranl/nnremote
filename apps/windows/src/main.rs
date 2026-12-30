#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app_engine;
#[cfg(windows)]
mod win_driver;

#[cfg(windows)]
fn default_data_root() -> std::path::PathBuf {
    std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("LOCALAPPDATA"))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("NNRemote")
}

#[cfg(windows)]
fn parse_log_level(
    default: tracing::level_filters::LevelFilter,
) -> tracing::level_filters::LevelFilter {
    let Ok(raw) = std::env::var("RUST_LOG") else {
        return default;
    };
    let mut best: Option<tracing::level_filters::LevelFilter> = None;
    for part in raw.split(',') {
        let token = part.rsplit('=').next().unwrap_or(part).trim();
        let lvl = match token.to_ascii_lowercase().as_str() {
            "off" => Some(tracing::level_filters::LevelFilter::OFF),
            "error" => Some(tracing::level_filters::LevelFilter::ERROR),
            "warn" => Some(tracing::level_filters::LevelFilter::WARN),
            "info" => Some(tracing::level_filters::LevelFilter::INFO),
            "debug" => Some(tracing::level_filters::LevelFilter::DEBUG),
            "trace" => Some(tracing::level_filters::LevelFilter::TRACE),
            _ => None,
        };
        if let Some(l) = lvl {
            best = Some(match best {
                Some(prev) => prev.max(l),
                None => l,
            });
        }
    }
    best.unwrap_or(default)
}

#[cfg(windows)]
fn main() {
    use std::sync::{Arc, Mutex};
    use app_engine::{AppEngine, EngineEvent};
    use nn_win_platform::autostart;
    use nn_win_platform::control_ui::{run_control_center, ControlUiHandle};
    use nn_win_platform::{UiCommand, WinAppConfig};
    use win_driver::WinPlatformDriver;

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--install-service") {
        let relaunch = args.iter().any(|a| a == "--relaunch");
        let _ = autostart::execute_install_service_cli(relaunch);
        return;
    }
    if args.iter().any(|a| a == "--uninstall-service") {
        let _ = autostart::execute_uninstall_service_cli();
        return;
    }
    if args.iter().any(|a| a == "--launch-service")
        && !autostart::is_process_elevated()
        && autostart::launch_installed_service()
    {
        return;
    }
    let start_minimized = args.iter().any(|a| a == "--minimized" || a == "--service-host");
    let force_service_host = args.iter().any(|a| a == "--service-host");

    tracing_subscriber::fmt()
        .with_max_level(parse_log_level(tracing::level_filters::LevelFilter::INFO))
        .init();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("nn-win-rt")
        .build()
        .expect("创建 tokio 运行时失败");

    let ui_handle_slot: Arc<Mutex<Option<ControlUiHandle>>> = Arc::new(Mutex::new(None));
    let ui_slot_cb = Arc::clone(&ui_handle_slot);
    let data_root = default_data_root();
    let saved_cfg = WinAppConfig::load_or_default(&data_root);

    let driver = Arc::new(WinPlatformDriver::new());
    let (mut engine, tx, mut rx) = AppEngine::new(
        data_root,
        driver,
        Arc::new(move |snap| {
            if let Some(ref handle) = *ui_slot_cb.lock().unwrap_or_else(|e| e.into_inner()) {
                handle.update_snapshot(snap);
            }
        }),
    );

    if force_service_host || saved_cfg.auto_start_host {
        let _ = tx.send(EngineEvent::Ui(UiCommand::StartHost {
            policy: saved_cfg.policy,
            relay_url: saved_cfg.relay_url.clone(),
            udp_port: saved_cfg.host_udp_port,
            read_only: false,
            clipboard_sync: saved_cfg.clipboard_sync,
        }));
    }
    if saved_cfg.auto_check_updates {
        let _ = tx.send(EngineEvent::Ui(UiCommand::CheckUpdates {
            user_initiated: false,
        }));
    }

    let initial_snapshot = engine.initial_snapshot();
    let engine_task = rt.spawn(async move {
        while let Some(ev) = rx.recv().await {
            if !engine.handle_event(ev).await {
                break;
            }
        }
    });

    let cmd_tx = tx.clone();
    let _ = run_control_center(
        initial_snapshot,
        start_minimized,
        move |handle| {
            *ui_handle_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        },
        move |cmd| {
            let _ = cmd_tx.send(EngineEvent::Ui(cmd));
        },
    );

    let _ = tx.send(EngineEvent::Ui(UiCommand::Shutdown));
    let _ = rt.block_on(engine_task);
}

#[cfg(not(windows))]
fn main() {
    eprintln!(
        "nn-win (NNRemote.exe) 为 Windows 原生桌面客户端；macOS 请运行 apps/macos/dist/NNRemote.app（通过 ./apps/macos/package-app.sh release 构建）。"
    );
}
