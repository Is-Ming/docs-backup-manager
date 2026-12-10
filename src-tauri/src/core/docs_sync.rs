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
    let mut command = Command::new("robocopy");
    command
        .arg(src)
        .arg(dst)
        .args(["/MIR", "/R:1", "/W:1", "/NFL", "/NDL", "/NP"]);

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW：否则每次同步都会闪一个控制台窗口
        command.creation_flags(0x0800_0000);
    }

    let output = command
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
    let mut command = Command::new("git");
    command.args(args).current_dir(vault);

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW：否则每次状态刷新都会闪一个控制台窗口
        command.creation_flags(0x0800_0000);
    }

    let output = command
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

/// `git diff --cached --quiet`：有暂存变更时退出码非 0。仅用于探测，输出被忽略。
fn git_diff_quiet(dir: &Path) -> std::io::Result<std::process::Output> {
    let mut command = Command::new("git");
    command.args(["diff", "--cached", "--quiet"]).current_dir(dir);

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }

    command.output()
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
        result.errors.push(format!("创建同步目录失败：{e}"));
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
                result.errors.push(humanize_error(&format!("{}：{e}", project.name)));
                let _ = store.record_event(
                    "sync_failed",
                    &humanize_error(&format!("{} 同步失败：{e:#}", project.name)),
                );
                let _ = store.upsert_state(&SyncStateRecord {
                    project_id: project.id,
                    last_sync: Some(now_string()),
                    push_status: Some("failed".into()),
                    last_error: Some(humanize_error(&format!("{e:#}"))),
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
                result.errors.push(humanize_error(&format!("git 备份失败：{e:#}")));
                let _ = store.set_backup_state(&super::docs_store::BackupState {
                    last_backup: Some(now_string()),
                    push_status: Some("failed".into()),
                    last_commit: None,
                    last_error: Some(format!("{e:#}")),
                });
                let _ = store.record_event("backup_failed", &humanize_error(&format!("备份失败：{e:#}")));
            }
        }
    }

    // 软件自身维护 README.md 索引（§1.1 显式例外）
    let _ = write_vault_readme(&vault, &settings, &projects, &project_states);
    // 软件自身维护跨设备注册表 projects.json（随批次 commit 推送）
    let _ = sync_registry_from_store(&vault, store);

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
        anyhow::bail!("同步目录不是 git 仓库：请先在备份页保存远端地址（会自动初始化）");
    }
    run_git(&vault, &["add", "-A"])?;
    let diff = git_diff_quiet(&vault)?;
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
        let staged = git_diff_quiet(vault);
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
        anyhow::bail!("同步目录不是 git 仓库");
    }
    let repo = git2::Repository::open(vault).map_err(|e| anyhow!("打开同步目录仓库失败：{e}"))?;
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
        anyhow::bail!("同步目录还不是 git 仓库，请先保存远端地址");
    }
    run_git(vault, &["add", "-A"]).ok();
    let staged = git_diff_quiet(vault)?;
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
        anyhow::bail!("旧同步目录已存在：{}", old.display());
    }
    std::fs::rename(vault, &old)
        .with_context(|| format!("保留旧同步目录失败：{}", old.display()))?;
    let parent = vault.parent().unwrap_or_else(|| Path::new("."));
    run_git(
        parent,
        &["clone", "--branch", &settings.branch, remote, &vault.to_string_lossy()],
    )
    .with_context(|| format!("从远端克隆失败；原同步目录已保留在 {}", old.display()))?;
    Ok(())
}

/// 单文件条目同步：robocopy 只接受目录，文件条目直接按内容比较后复制。
/// 返回（新增/变更、删除）。
fn sync_single_file(src: &Path, dst: &Path) -> Result<(i64, i64)> {
    let changed = match (std::fs::read(src), std::fs::read(dst)) {
        (Ok(a), Ok(b)) => a != b,
        (Ok(_), Err(_)) => true, // 落点不存在（或不可读）→ 视为新增
        (Err(e), _) => {
            return Err(anyhow!("读取源文件失败：{e}"))
                .with_context(|| format!("同步文件 {}", src.display()))
        }
    };
    if changed {
        std::fs::copy(src, dst)
            .with_context(|| format!("复制文件 {} → {}", src.display(), dst.display()))?;
        Ok((1, 0))
    } else {
        Ok((0, 0))
    }
}

/// 把底层错误翻译成用户可读、可自行处理的提示；无法识别时原样返回。
pub fn humanize_error(raw: &str) -> String {
    let low = raw.to_lowercase();
    let tip: Option<&str> = if low.contains("项目路径不存在") {
        Some("项目目录不存在。若项目已移动、重命名或删除，请移除该卡片后重新导入。")
    } else if low.contains("robocopy") && low.contains("exit 16") {
        Some("复制失败：路径无效或没有访问权限。请检查目录是否被其他程序占用（编辑器、网盘同步等）。")
    } else if low.contains("robocopy") {
        Some("复制失败。请检查磁盘剩余空间与目录权限后重试。")
    } else if low.contains("git 启动失败") || low.contains("program not found") {
        Some("找不到 git 命令。请确认已安装 Git 并加入 PATH，然后重启应用。")
    } else if low.contains("git_history_diverged") || low.contains("历史冲突") {
        Some("本地备份与远端历史不一致。请到「备份」页按红色提示条选择修复方式。")
    } else if low.contains("authentication") || low.contains("publickey") || low.contains("403") {
        Some("远端认证失败：请检查 git 凭据或 SSH key 配置。")
    } else if low.contains("could not resolve host")
        || low.contains("failed to connect")
        || low.contains("connection timed out")
        || low.contains("network")
    {
        Some("无法连接远端：请检查网络连接与远端地址是否正确。")
    } else if low.contains("拒绝访问") || low.contains("access is denied") {
        Some("没有访问权限：请关闭正在占用该目录的程序后重试。")
    } else {
        None
    };
    match tip {
        Some(t) => format!("{t}（详情：{raw}）"),
        None => raw.to_string(),
    }
}

/// 同步目录整体迁移：旧目录全部内容（含 .git）复制到新目录，旧目录保留不动。
pub fn migrate_vault(old: &Path, new: &Path) -> Result<()> {
    if !old.is_dir() {
        anyhow::bail!("原同步目录不存在：{}", old.display());
    }
    std::fs::create_dir_all(new)
        .with_context(|| format!("创建新同步目录失败：{}", new.display()))?;
    if std::fs::read_dir(new)
        .map(|mut d| d.next().is_some())
        .unwrap_or(true)
    {
        anyhow::bail!(
            "新同步目录已存在且非空：{}。请选择一个空目录（或不存在的路径）作为新同步目录",
            new.display()
        );
    }
    // /E 复制全部内容（含隐藏的 .git）；旧目录只作为源，不做任何改动
    let mut command = Command::new("robocopy");
    command
        .arg(old)
        .arg(new)
        .args(["/E", "/COPY:DAT", "/DCOPY:DAT", "/R:1", "/W:1", "/NFL", "/NDL", "/NP"]);

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }

    let output = command
        .output()
        .map_err(|e| anyhow!("robocopy 启动失败：{e}"))?;
    if !robocopy_ok(output.status.code()) {
        let stdout = decode_output(&output.stdout);
        anyhow::bail!(
            "迁移失败（robocopy exit {}）：{}",
            output.status.code().unwrap_or(-1),
            stdout.lines().rev().take(10).collect::<Vec<_>>().join("\n")
        );
    }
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
        let (a, d) = if src.is_file() {
            match sync_single_file(&src, &dst) {
                Ok(x) => x,
                Err(e) => {
                    if let Some(s) = store {
                        let msg = humanize_error(&format!("{}：{:#}", src.display(), e));
                        let _ = s.record_sync_history(project.id, 0, 0, false, Some(&msg));
                    }
                    return Err(e)
                        .with_context(|| format!("同步 {} → {}", src.display(), dst.display()));
                }
            }
        } else {
            match robocopy_mirror(&src, &dst) {
                Ok(x) => x,
                Err(e) => {
                    if let Some(s) = store {
                        let msg = humanize_error(&format!("{}：{:#}", src.display(), e));
                        let _ = s.record_sync_history(project.id, 0, 0, false, Some(&msg));
                    }
                    return Err(e)
                        .with_context(|| format!("同步 {} → {}", src.display(), dst.display()));
                }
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
    let diff = git_diff_quiet(vault)?;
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
        "- 同步目录：`{}`\n- 远端：{}\n- 生成时间：{}\n\n",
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

// ================= 跨设备注册表 projects.json =================

/// 注册表中的单个项目条目（随远端仓走，新设备克隆后即可获知）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct RegistryProject {
    pub name: String,
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub origin_paths: Vec<String>,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct VaultRegistry {
    #[serde(default)]
    pub projects: Vec<RegistryProject>,
}

pub fn registry_path(vault: &Path) -> PathBuf {
    vault.join("projects.json")
}

pub fn read_registry(vault: &Path) -> VaultRegistry {
    std::fs::read_to_string(registry_path(vault))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn write_registry(vault: &Path, reg: &VaultRegistry) -> Result<()> {
    std::fs::create_dir_all(vault)?;
    let json = serde_json::to_string_pretty(reg)?;
    std::fs::write(registry_path(vault), json)?;
    Ok(())
}

/// 把本机注册信息同步进 projects.json（每轮备份时调用，随批次 commit 推送）。
/// 本机已移除的项目从注册表中去掉（远端备份内容保留）。
pub fn sync_registry_from_store(vault: &Path, store: &DocsStore) -> Result<()> {
    let mut reg = read_registry(vault);
    let projects = store.list_projects()?;
    for p in &projects {
        let include: Vec<String> = serde_json::from_str(&p.include_json).unwrap_or_default();
        let origin_paths: Vec<String> =
            serde_json::from_str(&p.origin_paths_json).unwrap_or_default();
        if let Some(slot) = reg.projects.iter_mut().find(|r| r.name == p.name) {
            slot.include = include;
            for path in origin_paths {
                if !slot.origin_paths.contains(&path) {
                    slot.origin_paths.push(path);
                }
            }
        } else {
            reg.projects.push(RegistryProject {
                name: p.name.clone(),
                include,
                origin_paths,
            });
        }
    }
    let names: Vec<String> = projects.iter().map(|p| p.name.clone()).collect();
    reg.projects.retain(|r| names.contains(&r.name));
    write_registry(vault, &reg)
}

/// 关联项目时把新路径回写进注册表（追加去重，第三台设备可探测）。
pub fn registry_upsert_origin_path(vault: &Path, name: &str, path: &str) -> Result<()> {
    let mut reg = read_registry(vault);
    let slot = match reg.projects.iter_mut().find(|r| r.name == name) {
        Some(s) => s,
        None => {
            reg.projects.push(RegistryProject {
                name: name.to_string(),
                ..Default::default()
            });
            reg.projects.last_mut().unwrap()
        }
    };
    if !slot.origin_paths.iter().any(|p| p == path) {
        slot.origin_paths.push(path.to_string());
    }
    write_registry(vault, &reg)
}

// ================= 拉取（远端 → 备份目录） =================

/// git pull：fetch 后按本地/远端关系选择 fast-forward 或 merge；
/// 无本地提交（新设备刚 init 的空仓）直接 reset 到远端；
/// 历史无关（无共同祖先）抛 ERR_HISTORY_DIVERGED 专用错误。
pub fn pull_vault(vault: &Path, settings: &BackupSettings) -> Result<()> {
    if !vault.join(".git").exists() {
        anyhow::bail!("同步目录不是 git 仓库，请先在备份页保存远端地址");
    }
    let branch = &settings.branch;
    let origin_ref = format!("origin/{branch}");
    run_git(vault, &["fetch", "origin", branch])?;
    let has_head = run_git(vault, &["rev-parse", "--verify", "HEAD"]).is_ok();
    if !has_head {
        // 新设备空仓：直接对齐远端
        run_git(vault, &["reset", "--hard", &origin_ref])?;
        let _ = run_git(vault, &["branch", "--set-upstream-to", &origin_ref, branch]);
        return Ok(());
    }
    if run_git(vault, &["rev-parse", "HEAD", &origin_ref]) // 两引用相同则输出两行相同值
        .map(|s| {
            let lines: Vec<&str> = s.lines().collect();
            lines.len() == 2 && lines[0] == lines[1]
        })
        .unwrap_or(false)
    {
        return Ok(()); // 已是最新
    }
    if run_git(vault, &["merge-base", "HEAD", &origin_ref]).is_err() {
        anyhow::bail!(
            "{ERR_HISTORY_DIVERGED}本地备份仓与远端历史无关，无法拉取，请先修复连接"
        );
    }
    // 可 fast-forward 则 ff（本地无独立提交），否则常规 merge；冲突自动回滚
    if run_git(vault, &["merge-base", "--is-ancestor", "HEAD", &origin_ref]).is_ok() {
        run_git(vault, &["merge", "--ff-only", &origin_ref])?;
    } else if run_git(vault, &["merge-base", "--is-ancestor", &origin_ref, "HEAD"]).is_ok() {
        // 本地领先远端（未推送）：无需拉取
    } else {
        match run_git(vault, &["merge", "--no-edit", &origin_ref]) {
            Ok(_) => {}
            Err(me) => {
                let _ = run_git(vault, &["merge", "--abort"]);
                return Err(me).context("拉取远端变更失败（内容冲突，已自动回滚）");
            }
        }
    }
    Ok(())
}

// ================= 恢复（备份目录 → 项目目录，单项目） =================

/// 单次恢复的报告（预览与执行共用同一结构）。
#[derive(Debug, Default, serde::Serialize)]
pub struct RestoreReport {
    pub project: String,
    pub target: String,
    pub added: Vec<String>,
    pub updated: Vec<String>,
    /// (原路径, 改名保留路径)
    pub renamed: Vec<(String, String)>,
    pub deleted: Vec<String>,
    /// 恢复前留底目录（仅执行时生成；整目录留底改为仅受影响 include 条目，理由：项目目录含整个代码仓，全量复制代价大且不必要）
    pub backup_dir: Option<String>,
    pub dry_run: bool,
}

#[derive(Debug)]
enum RestoreAction {
    /// 备份文件 → 项目文件（目标不存在）
    Add { src: PathBuf, dst: PathBuf, rel: String },
    /// 本地文件只是落后于远端（mtime 更早、无本地修改迹象）：直接以远端覆盖
    Overwrite { src: PathBuf, dst: PathBuf, rel: String },
    /// 冲突：项目文件先改名保留，再以远端覆盖
    RenameOverwrite {
        src: PathBuf,
        dst: PathBuf,
        renamed_to: PathBuf,
        rel: String,
    },
    /// 远端已删除（严格镜像）：删除项目文件
    Delete { dst: PathBuf, rel: String },
}

/// 文件修改时间（用于"本地只是落后于远端"的判定；取不到返回 None）。
fn mtime_time(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// 本地文件 mtime 是否严格早于远端文件（落后 = 直接覆盖；相等或更新 = 可能本地修改 → 冲突）。
fn locally_stale(dst: &Path, src: &Path) -> bool {
    match (mtime_time(dst), mtime_time(src)) {
        (Some(a), Some(b)) => a < b,
        _ => false,
    }
}

/// 时间戳后缀（冲突改名用）：20261201
fn today_stamp() -> String {
    chrono::Local::now().format("%Y%m%d").to_string()
}

/// 为将要被覆盖/删除的项目文件生成"改名保留"路径：<stem>.local-<stamp><ext>，重名时追加序号。
fn local_keep_path(dst: &Path) -> PathBuf {
    let stem = dst
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = dst
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let parent = dst.parent().unwrap_or_else(|| Path::new("."));
    for i in 0.. {
        let name = if i == 0 {
            format!("{stem}.local-{}{ext}", today_stamp())
        } else {
            format!("{stem}.local-{}-{i}{ext}", today_stamp())
        };
        let cand = parent.join(name);
        if !cand.exists() {
            return cand;
        }
    }
    unreachable!()
}

/// 逐字节比较两个文件是否内容相同（先比大小，再分块比对）。
fn files_equal(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    if ma.len() != mb.len() {
        return false;
    }
    let (Ok(mut fa), Ok(mut fb)) = (std::fs::File::open(a), std::fs::File::open(b)) else {
        return false;
    };
    let mut ba = [0u8; 64 * 1024];
    let mut bb = [0u8; 64 * 1024];
    loop {
        let na = std::io::Read::read(&mut fa, &mut ba).unwrap_or(0);
        let nb = std::io::Read::read(&mut fb, &mut bb).unwrap_or(0);
        if na != nb {
            return false;
        }
        if na == 0 {
            return true;
        }
        if ba[..na] != bb[..nb] {
            return false;
        }
    }
}

/// 递归收集目录下 相对路径 -> 绝对路径。
fn walk_files(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk_files(&p, base, out);
        } else if let Ok(rel) = p.strip_prefix(base) {
            out.push((rel.to_string_lossy().replace('\\', "/"), p));
        }
    }
}

/// 递归复制文件（保留目录结构）。
fn copy_file(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(src, dst)?;
    Ok(())
}

/// 递归复制目录（留底用）。
fn copy_dir(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    let mut files = Vec::new();
    walk_files(src, src, &mut files);
    for (_, f) in &files {
        let target = dst.join(f.strip_prefix(src).unwrap_or(f));
        copy_file(f, &target)?;
    }
    Ok(())
}

/// 计算单个 include 条目的恢复计划（不落盘）。
/// 返回动作列表。报告里的 rel 一律为"条目名/相对路径"形式（如 docs/new.md）。
fn plan_entry(
    entry: &str,      // 原始 include 条目（如 "docs/"、"AGENTS.md"）
    src_entry: &Path, // 备份侧：backup/<项目>/<条目名>
    dst_entry: &Path, // 项目侧：<项目路径>/<条目>
    renamed_keys: &mut Vec<String>,
) -> Result<Vec<RestoreAction>> {
    let entry_label = entry.trim().trim_end_matches('/').replace('\\', "/");
    let mut actions = Vec::new();
    if !src_entry.exists() {
        return Ok(actions); // 备份中没有此条目：跳过（不删除项目里的）
    }
    if !dst_entry.exists() {
        // 整条目新增
        if src_entry.is_dir() {
            let mut files = Vec::new();
            walk_files(src_entry, src_entry, &mut files);
            for (rel, sp) in files {
                actions.push(RestoreAction::Add {
                    src: sp,
                    dst: dst_entry.join(&rel),
                    rel: format!("{entry_label}/{rel}"),
                });
            }
        } else {
            actions.push(RestoreAction::Add {
                src: src_entry.to_path_buf(),
                dst: dst_entry.to_path_buf(),
                rel: entry_label.clone(),
            });
        }
        return Ok(actions);
    }
    // 两侧都有：逐文件比对
    if src_entry.is_dir() && dst_entry.is_dir() {
        let mut src_files = Vec::new();
        walk_files(src_entry, src_entry, &mut src_files);
        let mut dst_files = Vec::new();
        walk_files(dst_entry, dst_entry, &mut dst_files);
        for (rel, sp) in &src_files {
            let dp = dst_entry.join(rel);
            let full_rel = format!("{entry_label}/{rel}");
            if !dp.exists() {
                actions.push(RestoreAction::Add {
                    src: sp.clone(),
                    dst: dp,
                    rel: full_rel,
                });
            } else if files_equal(sp, &dp) {
                // 内容一致：跳过
            } else if locally_stale(&dp, sp) {
                // 本地只是落后于远端（未本地修改）：直接覆盖
                actions.push(RestoreAction::Overwrite {
                    src: sp.clone(),
                    dst: dp,
                    rel: full_rel,
                });
            } else {
                let keep = local_keep_path(&dp);
                renamed_keys.push(format!("{}", dp.to_string_lossy().replace('\\', "/")));
                actions.push(RestoreAction::RenameOverwrite {
                    src: sp.clone(),
                    dst: dp,
                    renamed_to: keep,
                    rel: full_rel,
                });
            }
        }
        // 严格镜像：项目里有、备份里没有的文件 → 删除（改名保留的除外）
        for (rel, dp) in &dst_files {
            if !src_files.iter().any(|(r, _)| r == rel) {
                let key = format!("{}", dp.to_string_lossy().replace('\\', "/"));
                if renamed_keys.contains(&key) {
                    continue; // 刚改名保留的本机版本不删
                }
                actions.push(RestoreAction::Delete {
                    dst: dp.clone(),
                    rel: format!("{entry_label}/{rel}"),
                });
            }
        }
    } else if src_entry.is_file() && dst_entry.is_file() {
        if files_equal(src_entry, dst_entry) {
            // 一致：跳过
        } else if locally_stale(dst_entry, src_entry) {
            actions.push(RestoreAction::Overwrite {
                src: src_entry.to_path_buf(),
                dst: dst_entry.to_path_buf(),
                rel: entry_label,
            });
        } else {
            let keep = local_keep_path(dst_entry);
            renamed_keys.push(format!("{}", dst_entry.to_string_lossy().replace('\\', "/")));
            actions.push(RestoreAction::RenameOverwrite {
                src: src_entry.to_path_buf(),
                dst: dst_entry.to_path_buf(),
                renamed_to: keep,
                rel: entry_label,
            });
        }
    } else {
        // 一侧是文件另一侧是目录：以远端为准，先删除项目侧再整体复制
        anyhow::bail!(
            "条目类型冲突：备份侧与项目侧同名但类型不同（文件/目录），请手动处理：{}",
            dst_entry.display()
        );
    }
    Ok(actions)
}

/// 恢复单个项目：备份目录 → 项目目录。
/// dry_run = true 时只计算变更报告，不写任何文件（恢复确认弹窗的预览）。
/// 规则：以远端为准 + 冲突改名保留 + 执行前整目录留底（受影响条目）。
pub fn restore_project(
    vault: &Path,
    project_name: &str, // SafetyGate：调用方保证是安全子目录名
    target: &Path,      // 项目根目录（必须已存在）
    entries: &[String],
    dry_run: bool,
) -> Result<RestoreReport> {
    if !target.is_dir() {
        anyhow::bail!("项目路径不存在：{}", target.display());
    }
    let backup_dir = vault.join("backup").join(project_name);
    let mut report = RestoreReport {
        project: project_name.to_string(),
        target: target.to_string_lossy().into_owned(),
        dry_run,
        ..Default::default()
    };
    // ① 计划阶段：汇总所有条目的动作
    let mut all_actions: Vec<RestoreAction> = Vec::new();
    let mut affected_dst_entries: Vec<PathBuf> = Vec::new(); // 需要留底的条目
    let mut renamed_keys: Vec<String> = Vec::new();
    for entry in entries {
        let src_entry = backup_dir.join(
            Path::new(entry)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| entry.clone()),
        );
        let dst_entry = target.join(entry);
        let acts = plan_entry(entry, &src_entry, &dst_entry, &mut renamed_keys)?;
        if !acts.is_empty() {
            if dst_entry.exists() {
                affected_dst_entries.push(dst_entry);
            }
            all_actions.extend(acts);
        }
    }
    if all_actions.is_empty() {
        return Ok(report); // 无变更
    }
    // ② 报告填充
    for a in &all_actions {
        match a {
            RestoreAction::Add { rel, .. } => report.added.push(rel.clone()),
            RestoreAction::Overwrite { rel, .. } => report.updated.push(rel.clone()),
            RestoreAction::RenameOverwrite { dst, renamed_to, .. } => report.renamed.push((
                dst.to_string_lossy().replace('\\', "/"),
                renamed_to.to_string_lossy().replace('\\', "/"),
            )),
            RestoreAction::Delete { rel, .. } => report.deleted.push(rel.clone()),
        }
    }
    if dry_run {
        return Ok(report);
    }
    // ③ 留底：把受影响条目当前状态复制到 <项目>.pre-restore-<时间戳>/
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let keep_root = target.with_file_name(format!(
        "{}.pre-restore-{}",
        target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "project".into()),
        stamp
    ));
    std::fs::create_dir_all(&keep_root)?;
    for e in &affected_dst_entries {
        let name = e
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "entry".into());
        if e.is_dir() {
            copy_dir(e, &keep_root.join(name))?;
        } else {
            copy_file(e, &keep_root.join(name))?;
        }
    }
    report.backup_dir = Some(keep_root.to_string_lossy().replace('\\', "/"));
    // ④ 执行阶段：先改名保留，再覆盖/新增，最后删除
    for a in &all_actions {
        match a {
            RestoreAction::Add { src, dst, .. } => copy_file(src, dst)?,
            RestoreAction::Overwrite { src, dst, .. } => copy_file(src, dst)?,
            RestoreAction::RenameOverwrite {
                src,
                dst,
                renamed_to,
                ..
            } => {
                std::fs::rename(dst, renamed_to)?;
                copy_file(src, dst)?;
            }
            RestoreAction::Delete { dst, .. } => {
                let _ = std::fs::remove_file(dst);
            }
        }
    }
    // 清空目录收尾：删除因镜像而变空的目录（自底向上）
    for e in &affected_dst_entries {
        if e.is_dir() {
            remove_empty_dirs(e);
        }
    }
    Ok(report)
}

/// 自底向上删除空目录。
fn remove_empty_dirs(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            remove_empty_dirs(&p);
        }
    }
    if std::fs::read_dir(dir).map(|mut d| d.next().is_none()).unwrap_or(false) {
        let _ = std::fs::remove_dir(dir);
    }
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

#[cfg(test)]
mod restore_tests {
    use super::*;

    fn write(p: &Path, s: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, s).unwrap();
    }

    /// 备份侧先写、项目侧后写需要隔开时间以保证 mtime 严格有序。
    fn small_pause() {
        std::thread::sleep(std::time::Duration::from_millis(60));
    }

    #[test]
    fn restore_adds_overwrites_renames_and_deletes() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = tmp.path().join("vault");
        let backup = vault.join("backup").join("p1");
        let target = tmp.path().join("proj");
        std::fs::create_dir_all(&target).unwrap();

        // 项目侧先写：a.md 是上次同步后未改动过的旧状态（mtime 更早 → 直接覆盖）
        write(&target.join("docs").join("a.md"), "local-old");
        small_pause();
        // 备份侧后写：模拟另一台设备把 a.md 新版本推到了备份仓（mtime 更新）
        write(&backup.join("docs").join("a.md"), "remote-a-v2");
        write(&backup.join("docs").join("new.md"), "remote-new");
        small_pause();
        // b.md 本地修改（项目侧后写 → mtime 更新 → 冲突改名保留）、gone.md 将被删
        write(&backup.join("docs").join("b.md"), "remote-b");
        small_pause();
        write(&target.join("docs").join("b.md"), "local-edit");
        write(&target.join("docs").join("gone.md"), "x");

        let report =
            restore_project(&vault, "p1", &target, &["docs/".to_string()], false).unwrap();
        assert_eq!(report.added, vec!["docs/new.md".to_string()]);
        assert_eq!(report.updated, vec!["docs/a.md".to_string()]);
        assert_eq!(report.deleted, vec!["docs/gone.md".to_string()]);
        assert_eq!(report.renamed.len(), 1);
        assert!(report.renamed[0].0.ends_with("docs/b.md"));
        assert!(report.renamed[0].1.contains(".local-"));
        assert!(report.backup_dir.is_some());

        // 落盘校验
        assert_eq!(std::fs::read_to_string(target.join("docs/a.md")).unwrap(), "remote-a-v2");
        assert_eq!(std::fs::read_to_string(target.join("docs/new.md")).unwrap(), "remote-new");
        assert!(!target.join("docs/gone.md").exists());
        let keep_path = target.join("docs").join(&report.renamed[0].1.rsplit('/').next().unwrap());
        assert_eq!(std::fs::read_to_string(keep_path).unwrap(), "local-edit");
        // 留底目录包含 docs 原状
        let keep_root = report.backup_dir.unwrap();
        assert!(std::fs::read_to_string(
            std::path::PathBuf::from(&keep_root).join("docs").join("gone.md")
        )
        .is_ok());
    }

    #[test]
    fn restore_dry_run_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = tmp.path().join("vault");
        let backup = vault.join("backup").join("p1");
        let target = tmp.path().join("proj");
        std::fs::create_dir_all(&target).unwrap();
        write(&backup.join("docs").join("a.md"), "remote");
        write(&target.join("docs").join("a.md"), "local-edit");
        small_pause();

        let report =
            restore_project(&vault, "p1", &target, &["docs/".to_string()], true).unwrap();
        assert_eq!(report.renamed.len(), 1);
        assert!(report.backup_dir.is_none());
        // 未落盘
        assert_eq!(std::fs::read_to_string(target.join("docs/a.md")).unwrap(), "local-edit");
        assert!(target
            .with_file_name("proj.pre-restore-20")
            .parent()
            .and_then(|p| p.read_dir().ok())
            .map(|d| d
                .filter_map(|e| e.ok())
                .all(|e| !e.file_name().to_string_lossy().starts_with("proj.pre-restore")))
            .unwrap_or(true));
    }

    #[test]
    fn restore_noop_when_identical() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = tmp.path().join("vault");
        let backup = vault.join("backup").join("p1");
        let target = tmp.path().join("proj");
        std::fs::create_dir_all(&target).unwrap();
        write(&backup.join("docs").join("a.md"), "same");
        small_pause();
        write(&target.join("docs").join("a.md"), "same");
        let report =
            restore_project(&vault, "p1", &target, &["docs/".to_string()], false).unwrap();
        assert!(report.added.is_empty() && report.renamed.is_empty() && report.deleted.is_empty());
        assert!(report.backup_dir.is_none());
    }

    #[test]
    fn registry_roundtrip_and_upsert() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = tmp.path().join("vault");
        std::fs::create_dir_all(&vault).unwrap();
        let mut reg = VaultRegistry::default();
        reg.projects.push(RegistryProject {
            name: "a".into(),
            include: vec!["docs/".into()],
            origin_paths: vec!["D://x//a".into()],
        });
        write_registry(&vault, &reg).unwrap();
        registry_upsert_origin_path(&vault, "a", "D://x//a").unwrap(); // 去重
        registry_upsert_origin_path(&vault, "a", "F://y//a").unwrap(); // 追加
        registry_upsert_origin_path(&vault, "b", "D://x//b").unwrap(); // 新条目
        let reg = read_registry(&vault);
        let a = reg.projects.iter().find(|p| p.name == "a").unwrap();
        assert_eq!(a.origin_paths, vec!["D://x//a".to_string(), "F://y//a".to_string()]);
        let b = reg.projects.iter().find(|p| p.name == "b").unwrap();
        assert!(b.include.is_empty());
        assert_eq!(reg.projects.len(), 2);
    }
}
