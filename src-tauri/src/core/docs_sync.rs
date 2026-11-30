//! docs-backup-manager 同步引擎与批次 git 备份。
//!
//! 流程：项目目录 → robocopy /MIR → 中央目标 backup/<项目>/ →（git 模式）
//! 批次 commit → push。同步只写 `backup/<项目>/`；中央目标根目录 README.md
//! 由本引擎（软件自身）维护，属于设计文档 §1.1 的显式例外。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, Context, Result};

use super::docs_store::{BackupSettings, DocsStore, ProjectRecord, SyncStateRecord};

/// robocopy 退出码 0–7 为成功（bit0 有复制、bit1 有 extras 删除等），≥8 为失败。
fn robocopy_ok(code: Option<i32>) -> bool {
    matches!(code, Some(c) if (0..=7).contains(&c))
}

/// 解码子进程输出：优先 UTF-8，失败则按中文 Windows 的 OEM 代码页（GBK）。
/// robocopy 输出随系统语言与代码页变化，文本只用于错误信息展示。
fn decode_output(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => encoding_rs::GBK.decode(bytes).0.into_owned(),
    }
}

/// 递归收集目录下全部文件的 相对路径 -> (大小, 修改秒级时间戳)。
fn collect_files(dir: &Path, base: &Path, out: &mut HashMap<String, (u64, i64)>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_files(&p, base, out);
        } else if let Ok(meta) = e.metadata() {
            let rel = p
                .strip_prefix(base)
                .map(|r| r.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            out.insert(rel, (meta.len(), mtime));
        }
    }
}

/// 同步单个项目条目到中央目标。返回（新增/修改的文件数、删除的文件数）。
/// 增删统计通过同步前后对目标目录的文件快照对比得出——robocopy 的摘要
/// 表头随系统语言变化，解析文本不可靠。
fn robocopy_mirror(src: &Path, dst: &Path) -> Result<(i64, i64)> {
    let mut before = HashMap::new();
    collect_files(dst, dst, &mut before);

    // /MIR 镜像（目标多余文件将被删除）；/R:1 /W:1 重试；/NFL /NDL /NP 精简输出
    let output = Command::new("robocopy")
        .arg(src)
        .arg(dst)
        .args(["/MIR", "/R:1", "/W:1", "/NFL", "/NDL", "/NP"])
        .output()
        .map_err(|e| anyhow!("robocopy 启动失败：{e}"))?;
    let stdout = decode_output(&output.stdout);
    if !robocopy_ok(output.status.code()) {
        return Err(anyhow!(
            "robocopy 失败（exit {}）：{}",
            output.status.code().unwrap_or(-1),
            stdout.lines().rev().take(15).collect::<Vec<_>>().join("\n")
        ));
    }

    let mut after = HashMap::new();
    collect_files(dst, dst, &mut after);

    let mut added = 0i64;
    for (rel, meta) in &after {
        match before.get(rel) {
            None => added += 1,
            Some(old) if old != meta => added += 1, // 内容/大小/时间变化 = 重新复制
            _ => {}
        }
    }
    let deleted = before.keys().filter(|k| !after.contains_key(*k)).count() as i64;
    Ok((added, deleted))
}

/// 单个 include 条目的落点：目录镜像到 `<vault>/backup/<项目>/<同名目录>`；
/// 单文件复制到 `<vault>/backup/<项目>/<文件名>`。
fn target_for_entry(project_dir: &Path, entry: &str) -> PathBuf {
    let p = Path::new(entry);
    let name = p
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| entry.trim_end_matches(['/', '\\']).to_string());
    project_dir.join(name)
}

pub fn run_git(vault: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(vault)
        .output()
        .map_err(|e| anyhow!("git 启动失败：{e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() {
        return Err(anyhow!(
            "git {} 失败：{}{}",
            args.join(" "),
            stdout,
            stderr
        ));
    }
    Ok(stdout)
}

/// "本地备份仓与远端历史无关"专用错误前缀：前端据此弹出修复对话框。
pub const ERR_HISTORY_DIVERGED: &str = "GIT_HISTORY_DIVERGED: ";

/// push 失败是否属于"远端已 ahead"类被拒（可 fetch + merge 后重试）。
fn is_push_rejected(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}");
    msg.contains("non-fast-forward")
        || msg.contains("fetch first")
        || msg.contains("[rejected]")
        || msg.contains("failed to push some refs")
}

const PUSH_ATTEMPTS: usize = 3;

/// push + 被拒自动重试（参考 skills-manager git_backup §9 并发收敛）：
/// 另一设备先推送导致被拒时，fetch → merge → 再 push，最多 3 次；
/// 无共同祖先（历史无关）时不自动合并，抛 ERR_HISTORY_DIVERGED 专用错误。
fn push_with_retry(vault: &Path, branch: &str) -> Result<()> {
    let origin_ref = format!("origin/{branch}");
    for attempt in 0..PUSH_ATTEMPTS {
        match run_git(vault, &["push", "origin", branch]) {
            Ok(_) => return Ok(()),
            Err(e) => {
                if !is_push_rejected(&e) || attempt + 1 == PUSH_ATTEMPTS {
                    return Err(e);
                }
                log::info!(
                    "docs-backup: push rejected (attempt {}), fetch & merge retry",
                    attempt + 1
                );
                run_git(vault, &["fetch", "origin", branch])?;
                if run_git(vault, &["merge-base", "HEAD", &origin_ref]).is_err() {
                    anyhow::bail!(
                        "{ERR_HISTORY_DIVERGED}本地备份仓与远端历史无关，无法自动合并，需要修复连接"
                    );
                }
                match run_git(vault, &["merge", "--no-edit", &origin_ref]) {
                    Ok(_) => {}
                    Err(me) => {
                        let _ = run_git(vault, &["merge", "--abort"]);
                        return Err(me).context("合并远端变更失败（内容冲突，已自动回滚）");
                    }
                }
            }
        }
    }
    Ok(())
}

/// 备份仓与远端的健康关系（纯本地判定，无网络操作，基于最近一次 fetch 的引用）。
/// 返回：no_repo / no_remote / no_upstream / unrelated_histories / healthy。
pub fn detect_upstream_health(vault: &Path, settings: &BackupSettings) -> String {
    if !vault.join(".git").exists() {
        return "no_repo".into();
    }
    if settings.remote.is_none() {
        return "no_remote".into();
    }
    let origin_ref = format!("origin/{}", settings.branch);
    if run_git(vault, &["rev-parse", "--verify", &origin_ref]).is_err() {
        return "no_upstream".into();
    }
    if run_git(vault, &["merge-base", "HEAD", &origin_ref]).is_err() {
        return "unrelated_histories".into();
    }
    "healthy".into()
}

/// 探测远端分支是否已有提交（网络操作）。Ok(false) = 空仓 / 无该分支；
/// Err = 不可达或认证失败（调用方应降级为"照现状"，不阻塞保存）。
pub fn probe_remote_has_commits(vault: &Path, remote: &str, branch: &str) -> Result<bool> {
    std::fs::create_dir_all(vault)?;
    let out = run_git(vault, &["ls-remote", remote, &format!("refs/heads/{branch}")])
        .with_context(|| format!("探测远端仓库失败：{remote}"))?;
    Ok(!out.trim().is_empty())
}

/// 批次结果统计。
#[derive(Debug, Default, serde::Serialize)]
pub struct BatchResult {
    pub synced: usize,
    pub skipped: usize,
    pub failed: usize,
    pub added: i64,
    pub deleted: i64,
    pub committed: bool,
    pub pushed: bool,
    pub errors: Vec<String>,
}

/// 执行一轮同步：逐项目 robocopy，成功项目写入状态；全部完成后（git 模式）
/// 合并为 1 个批次 commit 并 push；更新中央目标 README.md 索引。
pub fn run_batch(store: &DocsStore) -> BatchResult {
    let mut result = BatchResult::default();

    let settings = match store.get_backup_settings() {
        Ok(s) => s,
        Err(e) => {
            result.errors.push(format!("读取设置失败：{e:#}"));
            return result;
        }
    };
    let vault = PathBuf::from(&settings.vault_path);
    if let Err(e) = std::fs::create_dir_all(vault.join("backup")) {
        result.errors.push(format!("创建备份目录失败：{e}"));
        return result;
    }

    let projects = match store.list_projects() {
        Ok(p) => p,
        Err(e) => {
            result.errors.push(format!("读取项目列表失败：{e:#}"));
            return result;
        }
    };

    let mut project_states: HashMap<String, (i64, i64)> = HashMap::new(); // name -> (added, deleted)
    for project in &projects {
        if !project.enabled {
            result.skipped += 1;
            continue;
        }
        match sync_one_project(&vault, project, Some(store)) {
            Ok((added, deleted)) => {
                result.synced += 1;
                result.added += added;
                result.deleted += deleted;
                project_states.insert(project.name.clone(), (added, deleted));
                if added + deleted > 0 {
                    let _ = store.record_event(
                        "sync_ok",
                        &format!("{} 同步完成：+{}/-{}", project.name, added, deleted),
                    );
                }
                let _ = store.upsert_state(&SyncStateRecord {
                    project_id: project.id,
                    last_sync: Some(now_string()),
                    added,
                    deleted,
                    push_status: Some("synced".into()),
                    ..Default::default()
                });
            }
            Err(e) => {
                result.failed += 1;
                result.errors.push(format!("{}：{e}", project.name));
                let _ = store.record_event(
                    "sync_failed",
                    &format!("{} 同步失败：{e:#}", project.name),
                );
                let _ = store.upsert_state(&SyncStateRecord {
                    project_id: project.id,
                    last_sync: Some(now_string()),
                    push_status: Some("failed".into()),
                    last_error: Some(format!("{e:#}")),
                    ..Default::default()
                });
            }
        }
    }

    // git 模式：中央目标存在 .git 时做批次 commit + push（受"自动备份"开关控制）
    let git_mode = vault.join(".git").exists();
    if git_mode && settings.auto_backup {
        match batch_git_backup(&vault, &settings, &projects, &project_states, &mut result) {
            Ok((committed, pushed, commit_sha)) => {
                result.committed = committed;
                result.pushed = pushed;
                if committed {
                    let _ = store.set_backup_state(&super::docs_store::BackupState {
                        last_backup: Some(now_string()),
                        push_status: Some(if pushed { "pushed" } else { "local" }.into()),
                        last_commit: commit_sha.clone(),
                        last_error: None,
                    });
                    let _ = store.record_event(
                        "backup_ok",
                        &format!(
                            "备份完成：commit {}，{}",
                            commit_sha.clone().unwrap_or_default(),
                            if pushed { "已推送远端" } else { "未配置远端，仅本地 commit" }
                        ),
                    );
                }
                for project in &projects {
                    if project_states.contains_key(&project.name) {
                        let mut state = store
                            .get_state(project.id)
                            .unwrap_or_else(|_| SyncStateRecord {
                                project_id: project.id,
                                ..Default::default()
                            });
                        state.push_status = if pushed { Some("ok".into()) } else { Some("failed".into()) };
                        state.last_commit = commit_sha.clone();
                        if !pushed {
                            state.last_error = Some("push 失败，下次同步自动补推".into());
                        } else {
                            state.last_error = None;
                        }
                        let _ = store.upsert_state(&state);
                    }
                }
            }
            Err(e) => {
                result.errors.push(format!("git 备份失败：{e:#}"));
                let _ = store.set_backup_state(&super::docs_store::BackupState {
                    last_backup: Some(now_string()),
                    push_status: Some("failed".into()),
                    last_commit: None,
                    last_error: Some(format!("{e:#}")),
                });
                let _ = store.record_event("backup_failed", &format!("备份失败：{e:#}"));
            }
        }
    }

    // 软件自身维护 README.md 索引（§1.1 显式例外）
    let _ = write_vault_readme(&vault, &settings, &projects, &project_states);

    result
}

/// 注册后的首次同步：只同步该项目本身，git 批次由下一轮统一收口。
pub fn run_batch_first_time(
    vault: &Path,
    project: &ProjectRecord,
    store: Option<&DocsStore>,
) -> Result<(i64, i64)> {
    std::fs::create_dir_all(vault.join("backup"))?;
    sync_one_project(vault, project, store)
}

/// 手动"立即备份"的结果。
#[derive(Debug, serde::Serialize)]
pub struct BackupOutcome {
    pub committed: bool,
    pub pushed: bool,
    pub sha: Option<String>,
}

/// 手动"立即备份"：不经同步，直接把备份仓当前内容 commit + push。
/// 返回 (是否产生了新 commit, 是否已推送, commit sha)。
pub fn run_backup_now(store: &DocsStore) -> Result<(bool, bool, Option<String>)> {
    let settings = store.get_backup_settings()?;
    let vault = PathBuf::from(&settings.vault_path);
    if !vault.join(".git").exists() {
        anyhow::bail!("备份目录不是 git 仓库：请先在备份页保存远端地址（会自动初始化）");
    }
    run_git(&vault, &["add", "-A"])?;
    let diff = Command::new("git")
        .args(["diff", "--cached", "--quiet"])
        .current_dir(&vault)
        .output()?;
    let mut committed = false;
    let mut sha: Option<String> = None;
    if diff.status.code() != Some(0) {
        let message = format!("backup: all-projects {} (manual)", now_string_short());
        run_git(&vault, &["commit", "-m", &message])?;
        sha = run_git(&vault, &["rev-parse", "--short", "HEAD"])
            .ok()
            .map(|s| s.trim().to_string());
        committed = true;
    } else {
        sha = run_git(&vault, &["rev-parse", "--short", "HEAD"])
            .ok()
            .map(|s| s.trim().to_string());
    }
    // 配置了远端就推送（含无新 commit 时补推上次未推送的提交）
    let mut pushed = false;
    let mut push_err: Option<String> = None;
    if settings.remote.is_some() {
        match push_with_retry(&vault, &settings.branch) {
            Ok(_) => pushed = true,
            Err(e) => push_err = Some(format!("{e:#}")),
        }
    }
    let _ = store.set_backup_state(&super::docs_store::BackupState {
        last_backup: Some(now_string()),
        push_status: Some(
            if pushed {
                "pushed"
            } else if settings.remote.is_none() {
                "local"
            } else {
                "failed"
            }
            .into(),
        ),
        last_commit: sha.clone(),
        last_error: push_err,
    });
    if committed {
        let _ = store.record_event(
            "backup_ok",
            &format!(
                "手动备份完成：commit {}，{}",
                sha.clone().unwrap_or_default(),
                if pushed { "已推送远端" } else { "未推送" }
            ),
        );
    } else if pushed {
        let _ = store.record_event("backup_ok", "备份仓无新变更，已补推远端");
    }
    Ok((committed, pushed, sha))
}

/// 保存远端时 ensure_git_repo 的探测结论。
pub enum EnsureRemoteOutcome {
    /// 正常就绪：远端为空、或本地历史与远端一致（可正常推拉）。
    Ready,
    /// 远端已有提交且与本地历史无关（如 GitHub 建仓时自动生成的 README、
    /// 或另一设备的备份）：不 push，交由用户选择修复方式。
    HistoryConflict,
}

/// 保存远端时确保备份目录是 git 仓库：没有则初始化并提交首个版本，
/// 然后写入/更新 origin 远端。远端为空则只保证仓库存在。
/// 配置了远端时先探测远端分支：已有提交且与本地历史无关 → HistoryConflict。
pub fn ensure_git_repo(
    vault: &Path,
    remote: Option<&str>,
    branch: &str,
) -> Result<EnsureRemoteOutcome> {
    std::fs::create_dir_all(vault)?;
    if !vault.join(".git").exists() {
        if run_git(vault, &["init", "-b", "main"]).is_err() {
            run_git(vault, &["init"])?;
        }
        run_git(vault, &["add", "-A"]).ok();
        let staged = Command::new("git")
            .args(["diff", "--cached", "--quiet"])
            .current_dir(vault)
            .output();
        if staged.map(|o| o.status.code() != Some(0)).unwrap_or(false) {
            run_git(vault, &["commit", "-m", "backup: init"])?;
        }
    }
    let Some(r) = remote else {
        return Ok(EnsureRemoteOutcome::Ready);
    };
    if r.trim().is_empty() {
        return Ok(EnsureRemoteOutcome::Ready);
    }
    let has_origin = run_git(vault, &["remote"])
        .map(|s| s.lines().any(|l| l.trim() == "origin"))
        .unwrap_or(false);
    if has_origin {
        run_git(vault, &["remote", "set-url", "origin", r])?;
    } else {
        run_git(vault, &["remote", "add", "origin", r])?;
    }
    // 探测远端分支：已有提交且与本地历史无关 → 交由用户修复（设计稿"保存远端时的探测分支"）
    let has_local_commits = run_git(vault, &["rev-parse", "--verify", "HEAD"]).is_ok();
    let origin_ref = format!("origin/{branch}");
    let conflict = match probe_remote_has_commits(vault, r, branch) {
        Ok(false) => false,
        Ok(true) => {
            let fetched = run_git(vault, &["fetch", "origin", branch]).is_ok();
            let remote_ref_ok = run_git(vault, &["rev-parse", "--verify", &origin_ref]).is_ok();
            if !has_local_commits {
                true // 本地还是空仓而远端已有内容：恢复优先
            } else {
                fetched
                    && remote_ref_ok
                    && run_git(vault, &["merge-base", "HEAD", &origin_ref]).is_err()
            }
        }
        Err(e) => {
            // 远端不可达/认证失败：不阻塞保存，备份时再报真实错误
            log::warn!("docs-backup: probe remote failed (continuing): {e:#}");
            false
        }
    };
    if conflict {
        Ok(EnsureRemoteOutcome::HistoryConflict)
    } else {
        Ok(EnsureRemoteOutcome::Ready)
    }
}

/// 把某个备份版本的内容导出到目标目录（副本恢复：不动备份仓当前状态，
/// 之后的同步轮次也不受影响），用于找回被删除/误改的文档。
pub fn restore_version(vault: &Path, sha: &str, target: &Path) -> Result<()> {
    if !vault.join(".git").exists() {
        anyhow::bail!("备份目录不是 git 仓库");
    }
    let repo = git2::Repository::open(vault).map_err(|e| anyhow!("打开备份仓失败：{e}"))?;
    let obj = repo
        .revparse_single(sha)
        .map_err(|e| anyhow!("找不到版本 {sha}：{e}"))?;
    obj.peel_to_commit()
        .map_err(|e| anyhow!("{sha} 不是备份版本：{e}"))?;
    std::fs::create_dir_all(target)?;
    let mut opts = git2::build::CheckoutBuilder::new();
    opts.force().target_dir(target);
    repo.checkout_tree(&obj, Some(&mut opts))
        .map_err(|e| anyhow!("导出版本失败：{e}"))?;
    Ok(())
}

/// 修复方式 A："保留本机内容，覆盖远端"——未提交内容先 commit 兜底，
/// 然后强制推送并建立跟踪（-u）。适用：远端是刚建的空仓（如只有 GitHub
/// 建仓时自动生成的 README），或确认远端内容已过时。
pub fn fix_force_push(vault: &Path, settings: &BackupSettings) -> Result<()> {
    std::fs::create_dir_all(vault)?;
    if !vault.join(".git").exists() {
        anyhow::bail!("备份目录还不是 git 仓库，请先保存远端地址");
    }
    run_git(vault, &["add", "-A"]).ok();
    let staged = Command::new("git")
        .args(["diff", "--cached", "--quiet"])
        .current_dir(vault)
        .output()?;
    if staged.status.code() != Some(0) {
        run_git(
            vault,
            &["commit", "-m", &format!("backup: fix (force align) {}", now_string_short())],
        )?;
    }
    run_git(vault, &["push", "-f", "-u", "origin", &settings.branch])
        .map_err(|e| e.context("强制推送失败"))?;
    Ok(())
}

/// 修复方式 B："以远端为准，恢复本机"——旧备份目录整个改名保留
/// （<原名>.old-时间戳），再从远端克隆回原路径。本机未推送的内容都在旧目录里。
pub fn fix_restore_from_remote(vault: &Path, settings: &BackupSettings) -> Result<()> {
    let remote = settings
        .remote
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow!("未配置远端地址"))?;
    if vault.join(".git").exists() {
        // 兜底：尽力把未提交内容先 commit
        run_git(vault, &["add", "-A"]).ok();
        let _ = run_git(vault, &["commit", "-m", "backup: save before restore-from-remote"]);
    }
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let base = vault
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "docs-vault".into());
    let old = vault.with_file_name(format!("{base}.old-{stamp}"));
    if old.exists() {
        anyhow::bail!("旧备份目录已存在：{}", old.display());
    }
    std::fs::rename(vault, &old)
        .with_context(|| format!("保留旧备份目录失败：{}", old.display()))?;
    let parent = vault.parent().unwrap_or_else(|| Path::new("."));
    run_git(
        parent,
        &["clone", "--branch", &settings.branch, remote, &vault.to_string_lossy()],
    )
    .with_context(|| format!("从远端克隆失败；原备份目录已保留在 {}", old.display()))?;
    Ok(())
}

fn sync_one_project(
    vault: &Path,
    project: &ProjectRecord,
    store: Option<&DocsStore>,
) -> Result<(i64, i64)> {
    let repo = PathBuf::from(&project.repo_path);
    if !repo.is_dir() {
        if let Some(s) = store {
            let _ = s.record_sync_history(project.id, 0, 0, false, Some("项目路径不存在"));
        }
        return Err(anyhow!("项目路径不存在：{}", repo.display()));
    }
    let entries: Vec<String> = serde_json::from_str(&project.include_json)
        .unwrap_or_else(|_| serde_json::from_str(super::docs_store::DEFAULT_INCLUDE_JSON).unwrap());
    let project_dir = vault.join("backup").join(&project.name);
    std::fs::create_dir_all(&project_dir)?;

    let mut added = 0i64;
    let mut deleted = 0i64;
    for entry in &entries {
        let src = repo.join(entry);
        if !src.exists() {
            continue; // 条目在项目中被删除：中央仓留存历史快照，不自动删除（§3.4）
        }
        let dst = target_for_entry(&project_dir, entry);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let (a, d) = match robocopy_mirror(&src, &dst) {
            Ok(x) => x,
            Err(e) => {
                if let Some(s) = store {
                    let msg = format!("{}：{e:#}", src.display());
                    let _ = s.record_sync_history(project.id, 0, 0, false, Some(&msg));
                }
                return Err(e)
                    .with_context(|| format!("同步 {} → {}", src.display(), dst.display()));
            }
        };
        added += a;
        deleted += d;
    }
    if let Some(s) = store {
        if added + deleted > 0 {
            let _ = s.record_sync_history(project.id, added, deleted, true, None);
        }
    }
    Ok((added, deleted))
}

/// git 批次备份：add → 判空 → commit（1 个批次）→ push（配置了 remote 才推）。
fn batch_git_backup(
    vault: &Path,
    settings: &BackupSettings,
    projects: &[ProjectRecord],
    project_states: &HashMap<String, (i64, i64)>,
    result: &mut BatchResult,
) -> Result<(bool, bool, Option<String>)> {
    run_git(vault, &["add", "-A"])?;
    // diff --cached --quiet：exit 0 = 无差异，exit 1 = 有差异
    let diff = Command::new("git")
        .args(["diff", "--cached", "--quiet"])
        .current_dir(vault)
        .output()?;
    if diff.status.code() == Some(0) {
        return Ok((false, false, None));
    }
    let failed = projects
        .iter()
        .filter(|p| !project_states.contains_key(&p.name))
        .count();
    let message = format!(
        "backup: all-projects {} ({} projects, +{}/-{}, {} failed)",
        now_string_short(),
        project_states.len(),
        result.added,
        result.deleted,
        failed
    );
    run_git(vault, &["commit", "-m", &message])?;

    let has_remote = run_git(vault, &["remote"])
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if !has_remote || settings.remote.is_none() {
        return Ok((true, false, None)); // 本地 git 仓：commit 即备份完成
    }
    let branch = &settings.branch;
    match push_with_retry(vault, branch) {
        Ok(_) => {
            let sha = run_git(vault, &["rev-parse", "--short", "HEAD"])
                .ok()
                .map(|s| s.trim().to_string());
            Ok((true, true, sha))
        }
        Err(e) => {
            result.errors.push(format!("push 失败（下次自动补推）：{e:#}"));
            let sha = run_git(vault, &["rev-parse", "--short", "HEAD"])
                .ok()
                .map(|s| s.trim().to_string());
            Ok((true, false, sha))
        }
    }
}

/// 更新中央目标根目录 README.md：项目索引 + 最后同步时间。
fn write_vault_readme(
    vault: &Path,
    settings: &BackupSettings,
    projects: &[ProjectRecord],
    project_states: &HashMap<String, (i64, i64)>,
) -> Result<()> {
    let mut content = String::from("# docs-backup-manager 备份索引\n\n");
    content.push_str("> 本文件由 docs-backup-manager 自动维护（软件自身路径，非同步落点）。\n\n");
    content.push_str(&format!(
        "- 备份目标：`{}`\n- 远端：{}\n- 生成时间：{}\n\n",
        vault.display(),
        settings.remote.as_deref().unwrap_or("（未配置，纯本地备份）"),
        now_string()
    ));
    content.push_str("| 项目 | 状态 | 变更(+/-) | 落点 |\n|---|---|---|---|\n");
    for p in projects {
        let status = if p.enabled { "启用" } else { "停用" };
        let diff = project_states
            .get(&p.name)
            .map(|(a, d)| format!("+{a}/-{d}"))
            .unwrap_or_else(|| "本轮无变更".into());
        content.push_str(&format!(
            "| {} | {} | {} | `backup/{}/` |\n",
            p.name, status, diff, p.name
        ));
    }
    std::fs::write(vault.join("README.md"), content)?;
    Ok(())
}

fn now_string() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

fn now_string_short() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M").to_string()
}

/// 后台调度：按设置间隔自动同步（auto_mode=on 时）。独立线程循环。
pub fn start_scheduler(store: std::sync::Arc<DocsStore>) {
    std::thread::spawn(move || {
        // 记录上次运行时间（分钟精度单调累计即可）
        let mut last_run_minute: u64 = 0;
        loop {
            std::thread::sleep(std::time::Duration::from_secs(30));
            let Ok(settings) = store.get_backup_settings() else {
                continue;
            };
            if !settings.auto_mode {
                continue;
            }
            let minute = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() / 60)
                .unwrap_or(0);
            let interval = (settings.interval_minutes.max(1) as u64).min(60 * 24 * 7);
            if minute.saturating_sub(last_run_minute) >= interval {
                last_run_minute = minute;
                log::info!("docs-backup: auto sync round start");
                let result = run_batch(&store);
                log::info!(
                    "docs-backup: auto sync round done (synced={}, failed={}, committed={}, pushed={})",
                    result.synced,
                    result.failed,
                    result.committed,
                    result.pushed
                );
                for err in &result.errors {
                    log::warn!("docs-backup: {err}");
                }
            }
        }
    });
}
