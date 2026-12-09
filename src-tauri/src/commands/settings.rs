//! 设置与窗口生命周期命令：通用 KV 设置、启动日志、退出与隐藏到托盘。

use std::sync::Arc;

use tauri::{Manager, State};

use crate::core::docs_store::DocsStore;
use crate::core::error::AppError;

/// 诊断用：前端把命名启动事件与耗时写进日志，用于关联
/// WebView2 启动、首帧与 refreshAppData 的耗时。
/// `label` 做清洗（去控制字符、限长 64），防止日志注入。
#[tauri::command]
pub fn log_startup_event(label: String, elapsed_ms: u64) {
    let sanitized: String = label
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    let display = if sanitized.is_empty() {
        "(empty)".to_string()
    } else {
        sanitized
    };
    log::info!("frontend startup: {display} {elapsed_ms} ms");
}

#[tauri::command]
pub async fn get_settings(
    key: String,
    store: State<'_, Arc<DocsStore>>,
) -> Result<Option<String>, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        store
            .get_setting(&key)
            .map_err(|e| AppError::io(e.to_string()))
    })
    .await?
}

#[tauri::command]
pub async fn set_settings(
    app: tauri::AppHandle,
    key: String,
    value: String,
    store: State<'_, Arc<DocsStore>>,
) -> Result<(), AppError> {
    let store = store.inner().clone();
    let key_for_store = key.clone();
    let value_for_store = value.clone();
    tauri::async_runtime::spawn_blocking(move || {
        store
            .set_setting(&key_for_store, &value_for_store)
            .map_err(|e| AppError::io(e.to_string()))?;
        // 关闭托盘图标时同步重置关闭行为为直接退出，
        // 避免"关闭窗口=隐藏到托盘"但托盘已不存在的死路。
        if key_for_store == "show_tray_icon" {
            let tray_enabled = matches!(
                value_for_store.trim().to_ascii_lowercase().as_str(),
                "true" | "1" | "yes" | "on"
            );
            if !tray_enabled {
                store
                    .set_setting("close_action", "close")
                    .map_err(|e| AppError::io(e.to_string()))?;
            }
        }
        Ok::<(), AppError>(())
    })
    .await??;

    if key == "show_tray_icon" {
        let enabled = matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "true" | "1" | "yes" | "on"
        );
        crate::set_tray_icon_enabled(&app, enabled).map_err(AppError::io)?;
    }
    Ok(())
}

#[tauri::command]
pub async fn app_exit(app: tauri::AppHandle) {
    let app_for_main = app.clone();
    if let Err(err) = app.run_on_main_thread(move || crate::quit_app(&app_for_main)) {
        log::error!("Failed to schedule app_exit on main thread: {err}");
        crate::quit_app(&app);
    }
}

/// 更新安装完成后由「立即重启」调用：以新版本重启应用。
/// restart() 直接替换进程（不返回），重启失败会 panic 由 panic_hook 记录。
#[tauri::command]
pub async fn app_restart(app: tauri::AppHandle) {
    app.restart();
}

#[derive(serde::Serialize)]
pub struct LogExportResult {
    pub zip_path: String,
    pub file_count: usize,
}

/// 崩溃/反馈用：把最近日志与 panic 记录打包成 zip 放到下载目录。
#[tauri::command]
pub async fn export_logs_zip(app: tauri::AppHandle) -> Result<LogExportResult, AppError> {
    use std::io::{Read, Write};

    let log_dir = app
        .path()
        .app_log_dir()
        .map_err(|e| AppError::io(format!("Failed to resolve log dir: {e}")))?;
    let app_name = app.package_info().name.clone();
    let app_version = app.config().version.clone().unwrap_or_default();

    tauri::async_runtime::spawn_blocking(move || {
        let downloads = dirs::download_dir()
            .or_else(dirs::home_dir)
            .ok_or_else(|| AppError::io("Failed to resolve Downloads directory"))?;
        std::fs::create_dir_all(&downloads).map_err(|e| AppError::io(e.to_string()))?;

        let timestamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
        let zip_path = downloads.join(format!("{app_name}-log-{timestamp}.zip"));

        let mut log_files: Vec<std::path::PathBuf> = Vec::new();
        if log_dir.exists() {
            if let Ok(entries) = std::fs::read_dir(&log_dir) {
                let mut all: Vec<(std::path::PathBuf, std::time::SystemTime)> = entries
                    .filter_map(|e| e.ok())
                    .filter(|e| e.path().extension().map(|x| x == "log").unwrap_or(false))
                    .filter(|e| e.file_name().to_string_lossy() != "last_panic.log")
                    .filter_map(|e| {
                        e.metadata()
                            .and_then(|m| m.modified())
                            .ok()
                            .map(|t| (e.path(), t))
                    })
                    .collect();
                all.sort_by(|a, b| b.1.cmp(&a.1));
                for (path, _) in all.into_iter().take(3) {
                    log_files.push(path);
                }
            }
        }
        let panic_path = log_dir.join("last_panic.log");

        let diagnostics = format!(
            "# Diagnostics\n\nExported: {ts}\n\n- App version: `{ver}`\n- Log files included: {count}\n",
            ts = chrono::Local::now().to_rfc3339(),
            ver = app_version,
            count = log_files.len() + if panic_path.exists() { 1 } else { 0 },
        );

        let file = std::fs::File::create(&zip_path).map_err(|e| AppError::io(e.to_string()))?;
        let mut zip = zip::ZipWriter::new(file);
        let opts: zip::write::FileOptions<()> = zip::write::FileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(0o644);

        zip.start_file("diagnostics.md", opts)
            .map_err(|e| AppError::io(e.to_string()))?;
        zip.write_all(diagnostics.as_bytes()).map_err(|e| AppError::io(e.to_string()))?;

        let mut included = 0usize;
        for path in &log_files {
            if let Ok(mut f) = std::fs::File::open(path) {
                let mut content = String::new();
                if f.read_to_string(&mut content).is_ok() {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "log.txt".into());
                    zip.start_file(name, opts)
                        .map_err(|e| AppError::io(e.to_string()))?;
                    zip.write_all(content.as_bytes()).map_err(|e| AppError::io(e.to_string()))?;
                    included += 1;
                }
            }
        }

        if panic_path.exists() {
            if let Ok(content) = std::fs::read_to_string(&panic_path) {
                zip.start_file("last_panic.log", opts)
                    .map_err(|e| AppError::io(e.to_string()))?;
                zip.write_all(content.as_bytes()).map_err(|e| AppError::io(e.to_string()))?;
                included += 1;
            }
        }

        zip.finish().map_err(|e| AppError::io(e.to_string()))?;

        Ok(LogExportResult {
            zip_path: zip_path.to_string_lossy().to_string(),
            file_count: included,
        })
    })
    .await?
}

#[tauri::command]
pub async fn hide_to_tray(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    store: State<'_, Arc<DocsStore>>,
) -> Result<(), AppError> {
    let show_tray_icon = {
        let store = store.inner().clone();
        tauri::async_runtime::spawn_blocking(move || {
            let value = store
                .get_setting("show_tray_icon")
                .map_err(|e| AppError::io(e.to_string()))?;
            Ok::<bool, AppError>(!matches!(
                value.as_deref().map(str::trim).map(str::to_ascii_lowercase),
                Some(v) if matches!(v.as_str(), "false" | "0" | "no" | "off")
            ))
        })
        .await??
    };

    if !show_tray_icon {
        crate::quit_app(&app);
        return Ok(());
    }

    window.hide().map_err(|e| AppError::io(e.to_string()))?;
    #[cfg(target_os = "macos")]
    {
        app.set_dock_visibility(false)
            .map_err(|e| AppError::io(format!("Failed to hide Dock icon on macOS: {e}")))?;
        app.set_activation_policy(tauri::ActivationPolicy::Accessory)
            .map_err(|e| {
                AppError::io(format!("Failed to set activation policy to Accessory: {e}"))
            })?;
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
    Ok(())
}
