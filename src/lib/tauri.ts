import { invoke } from "@tauri-apps/api/core";

/** 通用 KV 设置（show_tray_icon / close_action / theme / language）。 */
export const getSettings = (key: string) =>
  invoke<string | null>("get_settings", { key });

export const setSettings = (key: string, value: string) =>
  invoke<void>("set_settings", { key, value });

export const appExit = () => invoke<void>("app_exit");

/** 更新安装完成后以新版本重启应用（restart() 不返回）。 */
export const appRestart = () => invoke<void>("app_restart");

export const hideToTray = () => invoke<void>("hide_to_tray");

/** 诊断用：把前端启动事件与耗时写进日志。 */
export const logStartupEvent = (label: string, elapsedMs: number) =>
  invoke<void>("log_startup_event", { label, elapsedMs });

export interface LogExportResult {
  zip_path: string;
  file_count: number;
}

/** 把最近日志与 panic 记录打包成 zip（崩溃反馈用）。 */
export const exportLogsZip = () => invoke<LogExportResult>("export_logs_zip");
