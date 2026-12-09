//! docs-backup-manager Tauri 命令：项目注册、同步、状态、设置。

use std::sync::Arc;

use tauri::State;

use crate::core::docs_store::{
    BackupSettings, DocsStore, ProjectRecord, SyncStateRecord,
};
use crate::core::docs_sync;

/// 并发保护：桌面端手动同步与后台调度共用一把锁。
static SYNC_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[tauri::command]
pub async fn docs_list_projects(store: State<'_, Arc<DocsStore>>) -> Result<Vec<ProjectRecord>, String> {
    store.list_projects().map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn docs_add_project(
    store: State<'_, Arc<DocsStore>>,
    name: String,
    repo_path: String,
    include_json: Option<String>,
    exclude_json: Option<String>,
    manage_git_exclude: Option<bool>,
) -> Result<i64, String> {
    let id = store
        .add_project(
            &name,
            &repo_path,
            include_json.as_deref(),
            exclude_json.as_deref(),
            manage_git_exclude.unwrap_or(false),
        )
        .map_err(|e| e)?;
    let _ = store.record_event("project_added", &format!("导入了项目 {name}"));
    // 注册成功后立即执行首次同步
    let settings = store.get_backup_settings().map_err(|e| e.to_string())?;
    let vault = std::path::PathBuf::from(&settings.vault_path);
    let projects = store.list_projects().map_err(|e| e.to_string())?;
    if let Some(project) = projects.iter().find(|p| p.id == id) {
        match docs_sync::run_batch_first_time(&vault, project, Some(&store)) {
            Ok((added, deleted)) => {
                let _ = store.upsert_state(&SyncStateRecord {
                    project_id: id,
                    last_sync: Some(chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()),
                    added,
                    deleted,
                    push_status: Some("synced".into()),
                    ..Default::default()
                });
            }
            Err(e) => {
                let _ = store.upsert_state(&SyncStateRecord {
                    project_id: id,
                    last_sync: Some(chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()),
                    push_status: Some("failed".into()),
                    last_error: Some(docs_sync::humanize_error(&format!("{e:#}"))),
                    ..Default::default()
                });
            }
        }
    }
    Ok(id)
}

#[tauri::command]
pub async fn docs_remove_project(store: State<'_, Arc<DocsStore>>, id: i64) -> Result<(), String> {
    let name = store
        .list_projects()
        .ok()
        .and_then(|l| l.into_iter().find(|p| p.id == id))
        .map(|p| p.name)
        .unwrap_or_default();
    store.remove_project(id).map_err(|e| e.to_string())?;
    if !name.is_empty() {
        let _ = store.record_event("project_removed", &format!("移除了项目 {name}（备份快照保留）"));
    }
    Ok(())
}

#[tauri::command]
pub async fn docs_set_project_enabled(
    store: State<'_, Arc<DocsStore>>,
    id: i64,
    enabled: bool,
) -> Result<(), String> {
    let name = store
        .list_projects()
        .ok()
        .and_then(|l| l.into_iter().find(|p| p.id == id))
        .map(|p| p.name)
        .unwrap_or_default();
    store.set_project_enabled(id, enabled).map_err(|e| e.to_string())?;
    if !name.is_empty() {
        let _ = store.record_event(
            if enabled { "project_enabled" } else { "project_disabled" },
            &format!("{} 已{}自动同步", name, if enabled { "启用" } else { "停用" }),
        );
    }
    Ok(())
}

#[tauri::command]
pub async fn docs_get_state(
    store: State<'_, Arc<DocsStore>>,
    project_id: i64,
) -> Result<SyncStateRecord, String> {
    store.get_state(project_id).map_err(|e| e.to_string())
}

/// 更新项目同步清单（详情页编辑用）。
#[tauri::command]
pub async fn docs_set_project_include(
    store: State<'_, Arc<DocsStore>>,
    id: i64,
    include_json: String,
) -> Result<(), String> {
    store
        .set_project_include(id, &include_json)
        .map_err(|e| e.to_string())
}

/// 仅同步单个项目（不动其他项目）。
#[tauri::command]
pub async fn docs_sync_one(
    store: State<'_, Arc<DocsStore>>,
    app: tauri::AppHandle,
    id: i64,
) -> Result<(i64, i64), String> {
    use tauri::Emitter;
    let _guard = SYNC_LOCK.try_lock().map_err(|_| "已有同步任务在运行".to_string())?;
    let settings = store.get_backup_settings().map_err(|e| e.to_string())?;
    let vault = std::path::PathBuf::from(&settings.vault_path);
    let projects = store.list_projects().map_err(|e| e.to_string())?;
    let project = projects
        .iter()
        .find(|p| p.id == id)
        .ok_or_else(|| "项目不存在".to_string())?
        .clone();
    match docs_sync::run_batch_first_time(&vault, &project, Some(&store)) {
        Ok((added, deleted)) => {
            let _ = store.upsert_state(&SyncStateRecord {
                project_id: id,
                last_sync: Some(chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()),
                added,
                deleted,
                push_status: Some("synced".into()),
                ..Default::default()
            });
            if added + deleted > 0 {
                let _ = store.record_event(
                    "sync_ok",
                    &format!("{} 同步完成：+{}/-{}", project.name, added, deleted),
                );
            }
            let _ = app.emit("docs-sync-done", ());
            Ok((added, deleted))
        }
        Err(e) => {
            let msg = docs_sync::humanize_error(&format!("{e:#}"));
            let _ = store.upsert_state(&SyncStateRecord {
                project_id: id,
                last_sync: Some(chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()),
                push_status: Some("failed".into()),
                last_error: Some(msg.clone()),
                ..Default::default()
            });
            let _ = store.record_event("sync_failed", &format!("{} 同步失败：{msg}", project.name));
            Err(msg)
        }
    }
}

/// 立即同步一轮（手动触发）。单项目失败不影响其余项目。
#[tauri::command]
pub async fn docs_sync_now(
    store: State<'_, Arc<DocsStore>>,
    app: tauri::AppHandle,
) -> Result<docs_sync::BatchResult, String> {
    use tauri::Emitter;
    let _guard = SYNC_LOCK.try_lock().map_err(|_| "已有同步任务在运行".to_string())?;
    let result = docs_sync::run_batch(&store);
    // 通知前端刷新
    let _ = app.emit("docs-sync-done", &result);
    Ok(result)
}

#[tauri::command]
pub async fn docs_get_settings(store: State<'_, Arc<DocsStore>>) -> Result<BackupSettings, String> {
    store.get_backup_settings().map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn docs_set_settings(
    store: State<'_, Arc<DocsStore>>,
    vault_path: Option<String>,
    remote: Option<String>,
    branch: Option<String>,
    auto_mode: Option<bool>,
    auto_backup: Option<bool>,
    interval_minutes: Option<i64>,
) -> Result<serde_json::Value, String> {
    // 配置远端时确保备份目录已初始化为 git 仓库并写入 origin；
    // 探测到远端已有提交且与本地历史无关 → 返回 historyConflict，前端弹修复框
    let mut history_conflict = false;
    if let Some(r) = &remote {
        if !r.trim().is_empty() {
            let current = store.get_backup_settings().map_err(|e| e.to_string())?;
            let vault = current.vault_path;
            let branch_name = branch
                .as_deref()
                .filter(|b| !b.is_empty())
                .unwrap_or(&current.branch);
            match docs_sync::ensure_git_repo(
                std::path::Path::new(&vault),
                Some(r),
                branch_name,
            )
            .map_err(|e| e.to_string())?
            {
                docs_sync::EnsureRemoteOutcome::HistoryConflict => history_conflict = true,
                docs_sync::EnsureRemoteOutcome::Ready => {}
            }
        }
    }
    // 变更备份目录：把旧目录全部内容（含 .git）复制到新目录，迁移后跑一次 git 备份；
    // 旧目录保留不动，便于随时回退。复制失败则不动任何设置。
    let mut migrated = false;
    let mut backup_warning: Option<String> = None;
    if let Some(new_path) = vault_path.as_deref() {
        let new_path = new_path.trim();
        let current = store.get_backup_settings().map_err(|e| e.to_string())?;
        let old_path = current.vault_path.trim().to_string();
        if !new_path.is_empty() && !old_path.is_empty() && new_path != old_path {
            let old = std::path::Path::new(&old_path);
            if old.is_dir() {
                docs_sync::migrate_vault(old, std::path::Path::new(new_path))
                    .map_err(|e| docs_sync::humanize_error(&format!("{e:#}")))?;
                migrated = true;
            }
        }
    }
    store
        .set_backup_settings(
            vault_path.as_deref(),
            remote.as_deref(),
            branch.as_deref(),
            auto_mode,
            auto_backup,
            interval_minutes,
        )
        .map_err(|e| e.to_string())?;
    if migrated {
        // 已切换到新目录：立即跑一次 git 备份（提交历史里留下迁移节点）
        if let Err(e) = docs_sync::run_backup_now(&store) {
            backup_warning = Some(docs_sync::humanize_error(&e.to_string()));
        }
        let _ = store.record_event(
            "vault_migrated",
            &format!("备份目录已迁移（原目录保留）：{}", vault_path.as_deref().unwrap_or("")),
        );
    }
    Ok(serde_json::json!({
        "historyConflict": history_conflict,
        "migrated": migrated,
        "backupWarning": backup_warning,
    }))
}

/// 备份页状态：备份仓 git 信息 + 最近备份结果 + 体积/版本数 + 远端健康状态。
#[derive(serde::Serialize)]
pub struct BackupStatus {
    pub is_repo: bool,
    pub remote: Option<String>,
    pub branch: String,
    pub last_backup: Option<String>,
    pub push_status: Option<String>,
    pub last_commit: Option<String>,
    pub last_error: Option<String>,
    pub size_bytes: u64,
    pub version_count: i64,
    /// healthy / no_repo / no_remote / no_upstream / unrelated_histories
    pub upstream_health: String,
}

fn dir_size(dir: &std::path::Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    rd.flatten()
        .map(|e| {
            let p = e.path();
            if p.is_dir() {
                dir_size(&p)
            } else {
                e.metadata().map(|m| m.len()).unwrap_or(0)
            }
        })
        .sum()
}

#[tauri::command]
pub async fn docs_get_backup_status(store: State<'_, Arc<DocsStore>>) -> Result<BackupStatus, String> {
    let settings = store.get_backup_settings().map_err(|e| e.to_string())?;
    let vault = std::path::PathBuf::from(&settings.vault_path);
    let is_repo = vault.join(".git").exists();
    let state = store.get_backup_state().map_err(|e| e.to_string())?;
    let mut version_count = 0i64;
    if is_repo {
        if let Ok(n) = docs_sync::run_git(&vault, &["rev-list", "--count", "HEAD"]) {
            version_count = n.trim().parse().unwrap_or(0);
        }
    }
    Ok(BackupStatus {
        is_repo,
        remote: settings.remote,
        branch: settings.branch,
        last_backup: state.last_backup,
        push_status: state.push_status,
        last_commit: state.last_commit,
        last_error: state.last_error,
        size_bytes: if vault.exists() { dir_size(&vault) } else { 0 },
        version_count,
        upstream_health: if is_repo {
            let s2 = store.get_backup_settings().map_err(|e| e.to_string())?;
            docs_sync::detect_upstream_health(&vault, &s2)
        } else {
            "no_repo".to_string()
        },
    })
}

/// 同步清单"从目录选择"：枚举项目根目录下的条目（目录在前、文件在后）。
#[derive(serde::Serialize)]
pub struct ProjectEntry {
    pub name: String,
    pub is_dir: bool,
}

#[tauri::command]
pub async fn docs_list_project_entries(
    store: State<'_, Arc<DocsStore>>,
    project_id: Option<i64>,
    repo_path: Option<String>,
) -> Result<Vec<ProjectEntry>, String> {
    let path = match (repo_path, project_id) {
        (Some(p), _) if !p.trim().is_empty() => std::path::PathBuf::from(p.trim()),
        (_, Some(id)) => {
            let projects = store.list_projects().map_err(|e| e.to_string())?;
            projects
                .iter()
                .find(|p| p.id == id)
                .map(|p| std::path::PathBuf::from(&p.repo_path))
                .ok_or_else(|| "项目不存在".to_string())?
        }
        _ => return Err("缺少项目路径".to_string()),
    };
    if !path.is_dir() {
        return Err(format!(
            "项目目录不存在：{}。请先选择有效的项目目录",
            path.display()
        ));
    }
    let mut dirs: Vec<ProjectEntry> = Vec::new();
    let mut files: Vec<ProjectEntry> = Vec::new();
    let rd = std::fs::read_dir(&path).map_err(|e| format!("无法读取目录 {}：{e}", path.display()))?;
    for e in rd.flatten() {
        let p = e.path();
        let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        if p.is_dir() {
            if name == ".git" {
                continue; // 纯版本库内部目录，没有同步价值
            }
            dirs.push(ProjectEntry { name: format!("{name}/"), is_dir: true });
        } else {
            files.push(ProjectEntry { name, is_dir: false });
        }
    }
    dirs.sort_by(|a, b| a.name.cmp(&b.name));
    files.sort_by(|a, b| a.name.cmp(&b.name));
    dirs.extend(files);
    Ok(dirs)
}

/// 手动"立即备份"：整个备份仓 commit + push（与同步无关）。
#[tauri::command]
pub async fn docs_backup_now(
    store: State<'_, Arc<DocsStore>>,
    app: tauri::AppHandle,
) -> Result<docs_sync::BackupOutcome, String> {
    use tauri::Emitter;
    let _guard = SYNC_LOCK.try_lock().map_err(|_| "已有同步/备份任务在运行".to_string())?;
    let (committed, pushed, sha) =
        docs_sync::run_backup_now(&store).map_err(|e| docs_sync::humanize_error(&e.to_string()))?;
    // push 失败且本地与远端历史无关 → 返回专用错误，前端弹修复对话框
    if !pushed {
        let settings = store.get_backup_settings().map_err(|e| e.to_string())?;
        let vault = std::path::PathBuf::from(&settings.vault_path);
        if docs_sync::detect_upstream_health(&vault, &settings) == "unrelated_histories" {
            return Err(format!(
                "{}本地备份仓与远端历史无关，无法推送，请先修复连接",
                docs_sync::ERR_HISTORY_DIVERGED
            ));
        }
    }
    let _ = app.emit("docs-sync-done", ());
    Ok(docs_sync::BackupOutcome { committed, pushed, sha })
}

/// Git 历史修复（设计稿"修复同步配置"对话框，二选一）：
/// mode = "force_push"（保留本机内容，覆盖远端）| "restore_from_remote"（以远端为准，恢复本机）。
#[tauri::command]
pub async fn docs_fix_git_history(
    store: State<'_, Arc<DocsStore>>,
    app: tauri::AppHandle,
    mode: String,
) -> Result<serde_json::Value, String> {
    use tauri::Emitter;
    let _guard = SYNC_LOCK
        .try_lock()
        .map_err(|_| "已有同步/备份任务在运行".to_string())?;
    let settings = store.get_backup_settings().map_err(|e| e.to_string())?;
    let vault = std::path::PathBuf::from(&settings.vault_path);
    match mode.as_str() {
        "force_push" => docs_sync::fix_force_push(&vault, &settings).map_err(|e| e.to_string())?,
        "restore_from_remote" => {
            docs_sync::fix_restore_from_remote(&vault, &settings).map_err(|e| e.to_string())?
        }
        _ => return Err("无效的修复方式".into()),
    }
    // 修复后统一刷新备份仓状态：成功推送/对齐 → push_status = pushed
    let sha = docs_sync::run_git(&vault, &["rev-parse", "--short", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string());
    let _ = store.set_backup_state(&crate::core::docs_store::BackupState {
        last_backup: Some(chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()),
        push_status: Some("pushed".into()),
        last_commit: sha,
        last_error: None,
    });
    let _ = store.record_event(
        "backup_fixed",
        &format!(
            "Git 历史冲突已修复（{}）",
            if mode == "force_push" { "覆盖远端" } else { "恢复本机" }
        ),
    );
    let _ = app.emit("docs-sync-done", ());
    Ok(serde_json::json!({ "ok": true, "mode": mode }))
}

/// 备份历史：最近 30 个 commit（整个备份仓，全项目共享）。
#[derive(serde::Serialize)]
pub struct VersionRecord {
    pub sha: String,
    pub message: String,
    pub author: String,
    pub time: String,
}

#[tauri::command]
pub async fn docs_list_versions(store: State<'_, Arc<DocsStore>>) -> Result<Vec<VersionRecord>, String> {
    let settings = store.get_backup_settings().map_err(|e| e.to_string())?;
    let vault = std::path::PathBuf::from(&settings.vault_path);
    if !vault.join(".git").exists() {
        return Ok(Vec::new());
    }
    let out = docs_sync::run_git(
        &vault,
        &["log", "-n", "30", "--pretty=format:%h\x1f%s\x1f%an\x1f%ci"],
    )
    .map_err(|e| e.to_string())?;
    let versions = out
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\x1f');
            Some(VersionRecord {
                sha: parts.next()?.to_string(),
                message: parts.next().unwrap_or("").to_string(),
                author: parts.next().unwrap_or("").to_string(),
                time: parts.next().unwrap_or("").to_string(),
            })
        })
        .collect();
    Ok(versions)
}

/// 把某个备份版本导出到目标目录（副本恢复，不改动备份仓）。
#[tauri::command]
pub async fn docs_restore_version(
    store: State<'_, Arc<DocsStore>>,
    sha: String,
    target_dir: String,
) -> Result<(), String> {
    if sha.contains(|c: char| !c.is_ascii_hexdigit()) || sha.len() < 7 || sha.len() > 40 {
        return Err("无效的版本号".into());
    }
    let target = std::path::PathBuf::from(&target_dir);
    if !target.is_dir() {
        return Err("目标目录不存在".into());
    }
    let settings = store.get_backup_settings().map_err(|e| e.to_string())?;
    docs_sync::restore_version(std::path::Path::new(&settings.vault_path), &sha, &target)
        .map_err(|e| e.to_string())?;
    let _ = store.record_event(
        "restore",
        &format!("已把版本 {sha} 导出到 {}", target.display()),
    );
    Ok(())
}

/// 项目详情"文件"页签：列出备份目录中该项目同步内容的文件清单。
#[derive(serde::Serialize)]
pub struct BackupFileRow {
    pub path: String,
    pub size: u64,
    pub modified: String,
}

#[tauri::command]
pub async fn docs_list_backup_files(
    store: State<'_, Arc<DocsStore>>,
    name: String,
) -> Result<Vec<BackupFileRow>, String> {
    // SafetyGate：项目名只能是安全的子目录名
    if name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) || name == "." || name == ".."
    {
        return Err("无效的项目名".into());
    }
    let settings = store.get_backup_settings().map_err(|e| e.to_string())?;
    let dir = std::path::PathBuf::from(&settings.vault_path)
        .join("backup")
        .join(&name);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    fn walk(dir: &std::path::Path, base: &std::path::Path, out: &mut Vec<BackupFileRow>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, base, out);
            } else if let Ok(meta) = e.metadata() {
                let rel = p
                    .strip_prefix(base)
                    .map(|r| r.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .and_then(|d| {
                        chrono::DateTime::from_timestamp(d.as_secs() as i64, 0).map(|dt| {
                            dt.with_timezone(&chrono::Local)
                                .format("%Y-%m-%d %H:%M")
                                .to_string()
                        })
                    })
                    .unwrap_or_default();
                out.push(BackupFileRow {
                    path: rel,
                    size: meta.len(),
                    modified,
                });
            }
        }
    }
    let mut rows = Vec::new();
    walk(&dir, &dir, &mut rows);
    rows.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(rows)
}

/// 项目详情"同步历史"块：该项目最近 N 次同步记录（有变更或失败才记）。
#[tauri::command]
pub async fn docs_get_sync_history(
    store: State<'_, Arc<DocsStore>>,
    project_id: i64,
) -> Result<Vec<crate::core::docs_store::SyncHistoryRow>, String> {
    store.sync_history(project_id, 20).map_err(|e| e.to_string())
}

/// 首页近期动态。
#[tauri::command]
pub async fn docs_recent_events(store: State<'_, Arc<DocsStore>>) -> Result<Vec<crate::core::docs_store::EventRecord>, String> {
    store.recent_events(20).map_err(|e| e.to_string())
}

/// 项目详情"历史 → 恢复"子页签：该项目的恢复/关联记录。
#[tauri::command]
pub async fn docs_restore_history(
    store: State<'_, Arc<DocsStore>>,
    name: String,
) -> Result<Vec<crate::core::docs_store::EventRecord>, String> {
    if name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) || name == "." || name == ".."
    {
        return Err("无效的项目名".into());
    }
    store.restore_events(&name).map_err(|e| e.to_string())
}

/// 注册向导预览：按传入的 include 清单列出映射与目标现存文件数（dry-run 语义）。
#[tauri::command]
pub async fn docs_preview_project(
    store: State<'_, Arc<DocsStore>>,
    name: String,
    repo_path: String,
    include_json: Option<String>,
) -> Result<serde_json::Value, String> {
    // 向导预览：列出 include 条目及其落点与现存目标文件数（dry-run 语义）
    let settings = store.get_backup_settings().map_err(|e| e.to_string())?;
    let entries: Vec<String> = match include_json {
        Some(json) => serde_json::from_str(&json).map_err(|e| e.to_string())?,
        None => serde_json::from_str(crate::core::docs_store::DEFAULT_INCLUDE_JSON).unwrap_or_default(),
    };
    let repo = std::path::PathBuf::from(&repo_path);
    let mut rows: Vec<serde_json::Value> = Vec::new();
    for entry in &entries {
        let src = repo.join(entry);
        let target = std::path::Path::new(entry)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| entry.clone());
        let dst = std::path::PathBuf::from(&settings.vault_path)
            .join("backup")
            .join(&name)
            .join(target);
        let src_exists = src.exists();
        let dst_files = if dst.is_dir() {
            std::fs::read_dir(&dst).map(|d| d.count()).unwrap_or(0)
        } else {
            0
        };
        rows.push(serde_json::json!({
            "entry": entry,
            "src": src.to_string_lossy(),
            "dst": dst.to_string_lossy(),
            "srcExists": src_exists,
            "dstExistingFiles": dst_files,
        }));
    }
    Ok(serde_json::json!({ "rows": rows }))
}

// ================= 跨设备：远端项目一览 / 关联 / 恢复 =================

/// 远端（注册表 projects.json + backup/ 目录）里的项目条目，供"恢复与关联"页展示。
#[derive(serde::Serialize)]
pub struct RemoteProjectRow {
    pub name: String,
    /// 本机是否已注册该项目
    pub claimed: bool,
    /// 注册表里记录的、本机真实存在的候选路径（按原路径探测命中）
    pub suggested_path: Option<String>,
    /// 注册表里记录的全部历史路径（探测未命中时供手动指路参考）
    pub origin_paths: Vec<String>,
    /// include 清单（注册表侧，关联时继承）
    pub include: Vec<String>,
    /// 远端最后备份时间（backup/<项目> 最后一次被 commit 的时间）
    pub last_remote_time: Option<String>,
}

/// 远端项目一览：合并注册表条目与 backup/ 下有内容的目录（含未关联项目）。
#[tauri::command]
pub async fn docs_list_remote_projects(
    store: State<'_, Arc<DocsStore>>,
) -> Result<Vec<RemoteProjectRow>, String> {
    let settings = store.get_backup_settings().map_err(|e| e.to_string())?;
    let vault = std::path::PathBuf::from(&settings.vault_path);
    let reg = docs_sync::read_registry(&vault);
    let local = store.list_projects().map_err(|e| e.to_string())?;

    let mut names: Vec<String> = reg.projects.iter().map(|p| p.name.clone()).collect();
    if let Ok(rd) = std::fs::read_dir(vault.join("backup")) {
        for e in rd.flatten() {
            if e.path().is_dir() {
                let n = e.file_name().to_string_lossy().into_owned();
                if !names.contains(&n) {
                    names.push(n);
                }
            }
        }
    }

    let mut rows = Vec::new();
    for name in names {
        // SafetyGate：跳过不安全的目录名
        if name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
            || name == "."
            || name == ".."
        {
            continue;
        }
        let claimed = local.iter().any(|p| p.name == name);
        let reg_proj = reg.projects.iter().find(|p| p.name == name);
        let origin_paths = reg_proj.map(|p| p.origin_paths.clone()).unwrap_or_default();
        let suggested_path = origin_paths
            .iter()
            .find(|p| std::path::Path::new(p.as_str()).is_dir())
            .cloned();
        let last_remote_time = docs_sync::run_git(
            &vault,
            &["log", "-n", "1", "--pretty=format:%ci", "--", &format!("backup/{name}")],
        )
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
        rows.push(RemoteProjectRow {
            name,
            claimed,
            suggested_path,
            origin_paths,
            include: reg_proj.map(|p| p.include.clone()).unwrap_or_default(),
            last_remote_time,
        });
    }
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(rows)
}

/// 关联远端项目到本机：注册项目（继承注册表 include）+ 路径回写注册表 +
/// 可选立即恢复（拉取远端 → 备份目录 → 恢复到项目目录）。
#[tauri::command]
pub async fn docs_claim_project(
    store: State<'_, Arc<DocsStore>>,
    app: tauri::AppHandle,
    name: String,
    path: String,
    restore_now: bool,
) -> Result<serde_json::Value, String> {
    use tauri::Emitter;
    let _guard = SYNC_LOCK
        .try_lock()
        .map_err(|_| "已有同步/备份任务在运行".to_string())?;
    if name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        || name == "."
        || name == ".."
    {
        return Err("无效的项目名".into());
    }
    let target = std::path::PathBuf::from(&path);
    if !target.is_dir() {
        return Err("项目路径不存在".into());
    }
    let local = store.list_projects().map_err(|e| e.to_string())?;
    if local.iter().any(|p| p.name == name) {
        return Err("该项目已在本机注册".into());
    }
    let settings = store.get_backup_settings().map_err(|e| e.to_string())?;
    let vault = std::path::PathBuf::from(&settings.vault_path);
    let reg = docs_sync::read_registry(&vault);
    // include 继承注册表；注册表没有记录则用默认清单
    let include: Vec<String> = reg
        .projects
        .iter()
        .find(|p| p.name == name)
        .filter(|p| !p.include.is_empty())
        .map(|p| p.include.clone())
        .unwrap_or_else(|| {
            serde_json::from_str(crate::core::docs_store::DEFAULT_INCLUDE_JSON).unwrap_or_default()
        });
    let include_json =
        serde_json::to_string(&include).map_err(|e| e.to_string())?;

    let id = store
        .add_project(&name, &path, Some(&include_json), None, false)
        .map_err(|e| e)?;
    let _ = store.append_project_origin_path(id, &path);
    let _ = docs_sync::registry_upsert_origin_path(&vault, &name, &path);

    let mut report: Option<docs_sync::RestoreReport> = None;
    if restore_now {
        docs_sync::pull_vault(&vault, &settings).map_err(|e| format!("{e:#}"))?;
        let r = docs_sync::restore_project(&vault, &name, &target, &include, false)
            .map_err(|e| format!("{e:#}"))?;
        let _ = store.upsert_state(&SyncStateRecord {
            project_id: id,
            last_sync: Some(
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            ),
            push_status: Some("synced".into()),
            ..Default::default()
        });
        report = Some(r);
    }
    let _ = store.record_event(
        "project_claimed",
        &format!("关联了项目 {name}（{}）", target.display()),
    );
    let _ = app.emit("docs-sync-done", ());
    Ok(serde_json::json!({ "id": id, "report": report }))
}

/// 恢复单个项目：先拉取远端（备份目录 ← 远端），再 备份目录 → 项目目录。
/// dry_run = true 时只返回预览报告，不写任何文件。
#[tauri::command]
pub async fn docs_restore_project(
    store: State<'_, Arc<DocsStore>>,
    app: tauri::AppHandle,
    name: String,
    dry_run: bool,
) -> Result<docs_sync::RestoreReport, String> {
    use tauri::Emitter;
    // 拉取会改动备份仓，dry-run 也用同一把并发锁
    let _guard = SYNC_LOCK
        .try_lock()
        .map_err(|_| "已有同步/备份任务在运行".to_string())?;
    let projects = store.list_projects().map_err(|e| e.to_string())?;
    let project = projects
        .iter()
        .find(|p| p.name == name)
        .ok_or("项目未在本机注册")?
        .clone();
    let settings = store.get_backup_settings().map_err(|e| e.to_string())?;
    let vault = std::path::PathBuf::from(&settings.vault_path);
    docs_sync::pull_vault(&vault, &settings).map_err(|e| format!("{e:#}"))?;
    let entries: Vec<String> =
        serde_json::from_str(&project.include_json).unwrap_or_default();
    if entries.is_empty() {
        return Err("该项目未配置同步清单".into());
    }
    let target = std::path::PathBuf::from(&project.repo_path);
    let report = docs_sync::restore_project(&vault, &name, &target, &entries, dry_run)
        .map_err(|e| format!("{e:#}"))?;
    if !dry_run {
        let _ = store.record_event(
            "restore",
            &format!(
                "已恢复项目 {name}：覆盖 {} · 改名 {} · 删除 {} · 新增 {}",
                report.updated.len(),
                report.renamed.len(),
                report.deleted.len(),
                report.added.len()
            ),
        );
        let _ = store.upsert_state(&SyncStateRecord {
            project_id: project.id,
            last_sync: Some(
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            ),
            push_status: Some("synced".into()),
            ..Default::default()
        });
        let _ = app.emit("docs-sync-done", ());
    }
    Ok(report)
}
