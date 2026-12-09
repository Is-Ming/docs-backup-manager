use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{Emitter, Manager};
use tauri_plugin_window_state::{AppHandleExt, StateFlags, WindowExt};

pub mod commands;
pub mod core;

/// Shared flag: when true, CloseRequested should NOT be prevented.
pub static QUITTING: AtomicBool = AtomicBool::new(false);

const MAIN_TRAY_ID: &str = "docs-backup-manager-tray";
const TRAY_OPEN_VAULT_ID: &str = "tray-open-vault";

#[cfg(target_os = "macos")]
const CUSTOM_TRAY_ICON_BYTES: &[u8] = include_bytes!("../icons/tray/tray-icon-32.png");
#[cfg(not(target_os = "macos"))]
const CUSTOM_TRAY_ICON_BYTES: &[u8] = include_bytes!("../icons/tray/tray-icon-color-32.png");

fn parse_bool_setting(value: Option<String>, default: bool) -> bool {
    match value.as_deref().map(str::trim).map(str::to_ascii_lowercase) {
        Some(v) if matches!(v.as_str(), "true" | "1" | "yes" | "on") => true,
        Some(v) if matches!(v.as_str(), "false" | "0" | "no" | "off") => false,
        _ => default,
    }
}

fn is_tray_icon_enabled(store: &Arc<core::docs_store::DocsStore>) -> bool {
    let value = store.get_setting("show_tray_icon").ok().flatten();
    parse_bool_setting(value, true)
}

fn restore_main_window(app: &tauri::AppHandle) {
    let app_for_main = app.clone();
    if let Err(err) = app.run_on_main_thread(move || {
        #[cfg(target_os = "macos")]
        {
            if let Err(err) = app_for_main.set_dock_visibility(true) {
                log::error!("Failed to show Dock icon on macOS: {err}");
            }
            if let Err(err) = app_for_main.set_activation_policy(tauri::ActivationPolicy::Regular) {
                log::error!("Failed to set activation policy to Regular on macOS: {err}");
            }
            if let Err(err) = app_for_main.show() {
                log::error!("Failed to show app on macOS: {err}");
            }
        }

        if let Some(w) = app_for_main.get_webview_window("main") {
            if let Err(err) = w.show() {
                log::error!("Failed to show main window: {err}");
            }
            if let Err(err) = w.unminimize() {
                log::error!("Failed to unminimize main window: {err}");
            }
            if let Err(err) = w.set_focus() {
                log::error!("Failed to focus main window: {err}");
            }
        } else {
            log::error!("Main window not found while restoring from tray");
        }
    }) {
        log::error!("Failed to schedule restore_main_window on main thread: {err}");
    }
}

fn request_quit(app: &tauri::AppHandle) {
    let app_for_main = app.clone();
    if let Err(err) = app.run_on_main_thread(move || {
        quit_app(&app_for_main);
    }) {
        log::error!("Failed to schedule quit on main thread: {err}");
        // Fallback: attempt quit anyway.
        quit_app(app);
    }
}

fn load_custom_tray_icon() -> Option<tauri::image::Image<'static>> {
    let img = image::load_from_memory_with_format(CUSTOM_TRAY_ICON_BYTES, image::ImageFormat::Png)
        .ok()?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    Some(tauri::image::Image::new_owned(
        rgba.into_raw(),
        width,
        height,
    ))
}

/// 托盘菜单：应用名 / 打开主窗口 / 打开备份目录 / 退出。
fn build_tray_menu<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    vault_path: &str,
) -> tauri::Result<tauri::menu::Menu<R>> {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};

    let menu = Menu::new(app)?;

    let app_name = MenuItem::with_id(
        app,
        "tray-app-name",
        "docs-backup-manager",
        false,
        None::<&str>,
    )?;
    menu.append(&app_name)?;

    menu.append(&PredefinedMenuItem::separator(app)?)?;

    let show_item = MenuItem::with_id(app, "show", "打开主窗口", true, None::<&str>)?;
    menu.append(&show_item)?;

    let vault_label = if vault_path.is_empty() {
        "打开备份目录".to_string()
    } else {
        format!("打开备份目录（{vault_path}）")
    };
    let vault_item = MenuItem::with_id(app, TRAY_OPEN_VAULT_ID, vault_label, true, None::<&str>)?;
    menu.append(&vault_item)?;

    menu.append(&PredefinedMenuItem::separator(app)?)?;

    let quit_item = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    menu.append(&quit_item)?;

    Ok(menu)
}

/// 从托盘打开备份目录（读取当前设置里的 vault_path）。
fn open_vault_from_tray<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    let store = match app.try_state::<Arc<core::docs_store::DocsStore>>() {
        Some(s) => s.inner().clone(),
        None => return,
    };
    let vault = store
        .get_backup_settings()
        .map(|s| s.vault_path)
        .unwrap_or_default();
    tauri::async_runtime::spawn_blocking(move || {
        if vault.is_empty() {
            log::warn!("Tray open vault: no vault path configured");
            return;
        }
        let path = std::path::PathBuf::from(&vault);
        match core::file_manager::open_dir(&path) {
            Ok(status) if core::file_manager::exit_is_failure(status.success()) => {
                log::warn!("Tray open vault: file manager exited with status: {status}");
            }
            Ok(_) => {}
            Err(err) => log::warn!("Tray open vault failed: {err}"),
        }
    });
}

fn ensure_tray_icon(app: &tauri::AppHandle) -> tauri::Result<()> {
    if app.tray_by_id(MAIN_TRAY_ID).is_some() {
        return Ok(());
    }

    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let vault_path = app
        .try_state::<Arc<core::docs_store::DocsStore>>()
        .and_then(|s| s.get_backup_settings().ok().map(|b| b.vault_path))
        .unwrap_or_default();
    let menu = build_tray_menu(app, &vault_path)?;

    let mut builder = TrayIconBuilder::with_id(MAIN_TRAY_ID)
        .tooltip("docs-backup-manager")
        .menu(&menu)
        .on_menu_event(|app, event| {
            let id = event.id.as_ref();
            match id {
                "show" => restore_main_window(app),
                "quit" => request_quit(app),
                TRAY_OPEN_VAULT_ID => open_vault_from_tray(app),
                _ => {}
            }
        });

    if let Some(icon) = load_custom_tray_icon().or_else(|| app.default_window_icon().cloned()) {
        builder = builder.icon(icon);
    }

    #[cfg(target_os = "macos")]
    {
        builder = builder.icon_as_template(false);
    }

    // On macOS, left-click on tray icon opens the menu by default;
    // on Windows/Linux, left-click restores the window directly.
    if !cfg!(target_os = "macos") {
        builder = builder
            .show_menu_on_left_click(false)
            .on_tray_icon_event(|tray, event| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    restore_main_window(tray.app_handle());
                }
            });
    }

    let _tray = builder.build(app)?;
    log::debug!("Tray icon created");
    Ok(())
}

pub fn set_tray_icon_enabled(app: &tauri::AppHandle, enabled: bool) -> Result<(), String> {
    let app_for_main = app.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let result = if enabled {
            ensure_tray_icon(&app_for_main).map_err(|e| e.to_string())
        } else {
            let _ = app_for_main.remove_tray_by_id(MAIN_TRAY_ID);
            log::debug!("Tray icon removed");
            Ok(())
        };
        let _ = tx.send(result);
    })
    .map_err(|e| e.to_string())?;

    rx.recv()
        .map_err(|e| format!("Failed to receive tray update result: {e}"))?
}

/// Quit the application cleanly: destroy the main window, then exit.
pub fn quit_app(app: &tauri::AppHandle) {
    teardown_before_exit(app);
    app.exit(0);
}

fn teardown_before_exit(app: &tauri::AppHandle) {
    QUITTING.store(true, Ordering::SeqCst);
    let _ = app.save_window_state(
        StateFlags::SIZE | StateFlags::POSITION | StateFlags::MAXIMIZED | StateFlags::FULLSCREEN,
    );
    if let Some(w) = app.get_webview_window("main") {
        if let Err(err) = w.destroy() {
            log::error!("Failed to destroy main window while quitting: {err}");
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // docs-backup-manager：独立数据层与调度器（同步/备份流水线）
    let docs_store = Arc::new(
        core::docs_store::DocsStore::new(&core::docs_store::db_path())
            .expect("Failed to initialize docs-backup data store"),
    );
    core::docs_sync::start_scheduler(docs_store.clone());

    tauri::Builder::default()
        .manage(docs_store)
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            restore_main_window(app);
        }))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(
                    StateFlags::SIZE
                        | StateFlags::POSITION
                        | StateFlags::MAXIMIZED
                        | StateFlags::FULLSCREEN,
                )
                .build(),
        )
        .setup(|app| {
            app.handle().plugin(
                tauri_plugin_log::Builder::default()
                    .level(log::LevelFilter::Info)
                    .level_for("tao", log::LevelFilter::Warn)
                    .level_for("wry", log::LevelFilter::Warn)
                    .level_for("hyper", log::LevelFilter::Warn)
                    
                    .level_for("rustls", log::LevelFilter::Warn)
                    .max_file_size(5 * 1024 * 1024)
                    .rotation_strategy(tauri_plugin_log::RotationStrategy::KeepSome(3))
                    .timezone_strategy(tauri_plugin_log::TimezoneStrategy::UseLocal)
                    .format(|out, message, record| {
                        out.finish(format_args!(
                            "{} {:5} [{}] {}",
                            chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%.3f%:z"),
                            record.level(),
                            record.target(),
                            message
                        ))
                    })
                    .build(),
            )?;

            core::panic_log::install_panic_hook(app.handle().clone());
            log::info!(
                "app start: version={} os={} arch={}",
                app.config().version.clone().unwrap_or_default(),
                std::env::consts::OS,
                std::env::consts::ARCH
            );

            let store = app.state::<Arc<core::docs_store::DocsStore>>();
            if is_tray_icon_enabled(store.inner()) {
                ensure_tray_icon(app.handle())?;
            } else {
                log::info!("startup: tray icon disabled");
            }

            // Intercept window close — let frontend decide (close vs hide to tray)
            // When QUITTING is set, allow the close to proceed so the process fully exits.
            let win = app.get_webview_window("main").unwrap();
            let win_for_event = win.clone();
            win.on_window_event(move |event| {
                if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                    if QUITTING.load(Ordering::SeqCst) {
                        return; // allow close
                    }
                    win_for_event.emit("window-close-requested", ()).ok();
                    api.prevent_close();
                }
            });
            // A failed restore still shows the window at its default geometry.
            if let Err(err) = win.restore_state(
                StateFlags::SIZE
                    | StateFlags::POSITION
                    | StateFlags::MAXIMIZED
                    | StateFlags::FULLSCREEN,
            ) {
                log::warn!("Failed to restore saved window state: {err}");
            }
            win.show()?;

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            // Docs backup
            commands::docs_backup::docs_list_projects,
            commands::docs_backup::docs_add_project,
            commands::docs_backup::docs_remove_project,
            commands::docs_backup::docs_set_project_enabled,
            commands::docs_backup::docs_set_project_include,
            commands::docs_backup::docs_get_state,
            commands::docs_backup::docs_sync_now,
            commands::docs_backup::docs_sync_one,
            commands::docs_backup::docs_get_settings,
            commands::docs_backup::docs_set_settings,
            commands::docs_backup::docs_preview_project,
            commands::docs_backup::docs_list_project_entries,
            commands::docs_backup::docs_get_backup_status,
            commands::docs_backup::docs_backup_now,
            commands::docs_backup::docs_fix_git_history,
            commands::docs_backup::docs_list_versions,
            commands::docs_backup::docs_restore_version,
            commands::docs_backup::docs_list_backup_files,
            commands::docs_backup::docs_get_sync_history,
            commands::docs_backup::docs_recent_events,
            commands::docs_backup::docs_restore_history,
            commands::docs_backup::docs_list_remote_projects,
            commands::docs_backup::docs_claim_project,
            commands::docs_backup::docs_restore_project,
            // Settings & lifecycle
            commands::settings::get_settings,
            commands::settings::set_settings,
            commands::settings::log_startup_event,
            commands::settings::app_exit,
            commands::settings::hide_to_tray,
            commands::settings::export_logs_zip,
            commands::settings::app_restart,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen {
                has_visible_windows,
                ..
            } = event
            {
                if !has_visible_windows {
                    restore_main_window(app);
                }
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (app, event);
        });
}
