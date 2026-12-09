import { useCallback, useEffect, useState } from "react";
import { useNavigate } from "react-router-dom";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { toast } from "sonner";
import {
  Archive,
  FileText,
  Folder,
  FolderOpen,
  MoreHorizontal,
  Plus,
  RefreshCw,
  Settings2,
  CheckCircle2,
  XCircle,
  Clock,
  X,
  Download,
  Link2,
} from "lucide-react";
import { ConfirmDialog } from "../components/ConfirmDialog";
import { ToggleSwitch } from "../components/ToggleSwitch";

interface ProjectRecord {
  id: number;
  name: string;
  repo_path: string;
  enabled: boolean;
  include_json: string;
  exclude_json: string;
  manage_git_exclude: boolean;
}

interface SyncStateRecord {
  project_id: number;
  last_sync: string | null;
  added: number;
  deleted: number;
  last_commit: string | null;
  push_status: string | null;
  last_error: string | null;
}

interface BackupSettings {
  vault_path: string;
  remote: string | null;
  branch: string;
  auto_mode: boolean;
  interval_minutes: number;
}

interface BatchResult {
  synced: number;
  skipped: number;
  failed: number;
  added: number;
  deleted: number;
  committed: boolean;
  pushed: boolean;
  errors: string[];
}

interface PreviewRow {
  entry: string;
  src: string;
  dst: string;
  srcExists: boolean;
  dstExistingFiles: number;
}

/// 项目目录内容条目（同步清单"从目录选择"用）
interface ProjectEntry {
  name: string;
  is_dir: boolean;
}

/// 远端（注册表 + backup/）里的项目条目：含未关联项目
interface RemoteProjectRow {
  name: string;
  claimed: boolean;
  suggested_path: string | null;
  origin_paths: string[];
  include: string[];
  last_remote_time: string | null;
}

/// 恢复报告（预览与执行共用）
interface RestoreReport {
  project: string;
  target: string;
  added: string[];
  updated: string[];
  renamed: [string, string][];
  deleted: string[];
  backup_dir: string | null;
  dry_run: boolean;
}

const PRESET_ENTRIES = ["docs/", "openspec/", "AGENTS.md", ".codebuddy/", ".workbuddy/memory/"];

const basenameOf = (p: string) =>
  p.replace(/[\\/]+$/, "").split(/[\\/]/).pop() ?? "";

const emptySettings: BackupSettings = {
  vault_path: "",
  remote: null,
  branch: "main",
  auto_mode: true,
  interval_minutes: 60,
};

export function BackupCenter() {
  const navigate = useNavigate();
  const [projects, setProjects] = useState<ProjectRecord[]>([]);
  const [states, setStates] = useState<Record<number, SyncStateRecord>>({});
  const [settings, setSettings] = useState<BackupSettings>(emptySettings);
  const [syncing, setSyncing] = useState(false);
  const [showAdd, setShowAdd] = useState(false);
  const [showRemove, setShowRemove] = useState<ProjectRecord | null>(null);
  const [previewRows, setPreviewRows] = useState<PreviewRow[]>([]);
  const [showPreview, setShowPreview] = useState(false);
  const [menuOpenId, setMenuOpenId] = useState<number | null>(null);
  const [showDetail, setShowDetail] = useState<ProjectRecord | null>(null);
  const [showDetailOpen, setShowDetailOpen] = useState(false);
  const [detailEntries, setDetailEntries] = useState<string[]>([]);
  const [detailCustom, setDetailCustom] = useState("");
  const [detailTab, setDetailTab] = useState<"overview" | "history">("overview");
  const [detailHistTab, setDetailHistTab] = useState<"sync" | "restore" | "backup">("sync");
  const [detailRestoreHistory, setDetailRestoreHistory] = useState<
    { ts: string; kind: string; message: string }[] | null
  >(null);
  const [detailFiles, setDetailFiles] = useState<
    { path: string; size: number; modified: string }[] | null
  >(null);
  const [detailVersions, setDetailVersions] = useState<
    { sha: string; message: string; author: string; time: string }[] | null
  >(null);
  const [detailSyncHistory, setDetailSyncHistory] = useState<
    { ts: string; added: number; deleted: number; ok: boolean; error: string | null }[] | null
  >(null);
  const [bk, setBk] = useState<{
    remote: string | null;
    last_backup: string | null;
    push_status: string | null;
  } | null>(null);

  // 恢复与关联（跨设备）
  const [remoteProjects, setRemoteProjects] = useState<RemoteProjectRow[]>([]);
  const [restoreTarget, setRestoreTarget] = useState<ProjectRecord | null>(null);
  const [restorePreview, setRestorePreview] = useState<RestoreReport | null>(null);
  const [restoring, setRestoring] = useState(false);
  const [claimRow, setClaimRow] = useState<RemoteProjectRow | null>(null);
  const [claimPath, setClaimPath] = useState("");
  const [claimRestoreNow, setClaimRestoreNow] = useState(true);
  const [claiming, setClaiming] = useState(false);

  // 注册表单
  const [formName, setFormName] = useState("");
  const [formPath, setFormPath] = useState("");
  // 同步清单：常见条目勾选 + 自定义条目
  const [includeEntries, setIncludeEntries] = useState<string[]>(["docs/"]);
  const [customEntry, setCustomEntry] = useState("");

  // 同步清单"从目录选择"：弹出项目目录内容清单勾选
  const [entryBrowser, setEntryBrowser] = useState<
    null | { target: "form" | "detail"; repoPath: string }
  >(null);
  const [browserEntries, setBrowserEntries] = useState<ProjectEntry[] | null>(null);
  const [browserPicked, setBrowserPicked] = useState<string[]>([]);
  const [browserLoading, setBrowserLoading] = useState(false);

  const toggleEntry = (entry: string) => {
    setIncludeEntries((prev) =>
      prev.includes(entry) ? prev.filter((e) => e !== entry) : [...prev, entry]
    );
  };

  const addCustomEntry = () => {
    const entry = customEntry.trim().replace(/\\/g, "/");
    if (!entry) return;
    if (includeEntries.includes(entry)) {
      toast.warning("该条目已在清单中");
      setCustomEntry("");
      return;
    }
    setIncludeEntries((prev) => [...prev, entry]);
    setCustomEntry("");
  };

  const openEntryBrowser = async (target: "form" | "detail") => {
    const repoPath =
      target === "form" ? formPath.trim() : (showDetail?.repo_path ?? "").trim();
    if (!repoPath) {
      toast.error(target === "form" ? "请先选择项目路径" : "该项目未配置路径");
      return;
    }
    setEntryBrowser({ target, repoPath });
    setBrowserEntries(null);
    setBrowserPicked([]);
    setBrowserLoading(true);
    try {
      setBrowserEntries(
        await invoke<ProjectEntry[]>("docs_list_project_entries", { repoPath })
      );
    } catch (e) {
      toast.error(`读取目录失败：${e}`);
      setEntryBrowser(null);
    } finally {
      setBrowserLoading(false);
    }
  };

  const toggleBrowserPicked = (name: string) => {
    setBrowserPicked((prev) =>
      prev.includes(name) ? prev.filter((e) => e !== name) : [...prev, name]
    );
  };

  const confirmEntryBrowser = () => {
    if (!entryBrowser) return;
    const current =
      entryBrowser.target === "form" ? includeEntries : detailEntries;
    const toAdd = browserPicked.filter((e) => !current.includes(e));
    if (toAdd.length > 0) {
      const adder =
        entryBrowser.target === "form" ? setIncludeEntries : setDetailEntries;
      adder((prev) => [...prev, ...toAdd]);
    }
    toast.success(
      toAdd.length > 0 ? `已添加 ${toAdd.length} 个条目` : "未新增条目"
    );
    setEntryBrowser(null);
  };

  const refresh = useCallback(async () => {
    try {
      const list = await invoke<ProjectRecord[]>("docs_list_projects");
      setProjects(list);
      const map: Record<number, SyncStateRecord> = {};
      for (const p of list) {
        map[p.id] = await invoke<SyncStateRecord>("docs_get_state", { projectId: p.id });
      }
      setStates(map);
      setBk(
        await invoke("docs_get_backup_status") as {
          remote: string | null;
          last_backup: string | null;
          push_status: string | null;
        }
      );
      setRemoteProjects(
        await invoke<RemoteProjectRow[]>("docs_list_remote_projects")
      );
    } catch (e) {
      toast.error(`加载项目失败：${e}`);
    }
  }, []);

  useEffect(() => {
    refresh();
    invoke<BackupSettings>("docs_get_settings").then(setSettings);
    const unlisten = listen("docs-sync-done", () => refresh());
    return () => {
      unlisten.then((fn) => fn());
    };
  }, [refresh]);

  const handleSyncNow = async () => {
    setSyncing(true);
    try {
      const result = await invoke<BatchResult>("docs_sync_now");
      if (result.failed === 0 && result.errors.length === 0) {
        toast.success(
          `同步完成：${result.synced} 个项目，+${result.added}/-${result.deleted}` +
            (result.committed ? (result.pushed ? "，已 commit + push" : "，已 commit") : "")
        );
      } else if (result.synced > 0) {
        toast.warning(
          `部分完成：成功 ${result.synced}，失败 ${result.failed}` +
            (result.errors.length ? `：${result.errors[0]}` : "")
        );
      } else {
        toast.error(`同步失败：${result.errors[0] ?? "无项目或无变更"}`);
      }
      refresh();
    } catch (e) {
      toast.error(`同步失败：${e}`);
    } finally {
      setSyncing(false);
    }
  };

  const browsePath = async () => {
    try {
      const picked = await openDialog({ directory: true, multiple: false, title: "选择项目目录" });
      if (typeof picked === "string" && picked) {
        setFormPath(picked);
        if (!formName.trim()) {
          setFormName(basenameOf(picked));
        }
      }
    } catch (e) {
      toast.error(`打开目录选择器失败：${e}`);
    }
  };

  const openPreview = async () => {
    const path = formPath.trim();
    if (!path) {
      toast.error("请先选择项目路径");
      return;
    }
    const name = formName.trim() || basenameOf(path);
    if (!name) {
      toast.error("请填写项目名与路径");
      return;
    }
    if (includeEntries.length === 0) {
      toast.error("请至少选择一个同步条目");
      return;
    }
    try {
      const res = await invoke<{ rows: PreviewRow[] }>("docs_preview_project", {
        name,
        repoPath: path,
        includeJson: JSON.stringify(includeEntries),
      });
      setPreviewRows(res.rows);
      setShowPreview(true);
    } catch (e) {
      toast.error(`预览失败：${e}`);
    }
  };

  const handleAdd = async () => {
    const path = formPath.trim();
    if (!path) {
      toast.error("请先选择项目路径");
      return;
    }
    const name = formName.trim() || basenameOf(path);
    if (!name) {
      toast.error("请填写项目名");
      return;
    }
    if (includeEntries.length === 0) {
      toast.error("请至少选择一个同步条目");
      return;
    }
    try {
      await invoke("docs_add_project", {
        name,
        repoPath: path,
        includeJson: JSON.stringify(includeEntries),
      });
      toast.success("项目已注册并完成首次同步");
      setShowAdd(false);
      setFormName("");
      setFormPath("");
      setIncludeEntries(["docs/"]);
      setCustomEntry("");
      refresh();
    } catch (e) {
      toast.error(`导入失败：${e}`);
    }
  };

  const handleSyncOne = async (p: ProjectRecord) => {
    try {
      const [added, deleted] = await invoke<[number, number]>("docs_sync_one", { id: p.id });
      toast.success(`${p.name} 同步完成：+${added}/-${deleted}`);
      refresh();
    } catch (e) {
      toast.error(`${p.name} 同步失败：${e}`);
      refresh();
    }
  };

  // 恢复（备份目录 → 项目目录）：先拉取远端并生成预览，确认后执行
  const openRestore = async (p: ProjectRecord) => {
    setRestoring(true);
    try {
      const report = await invoke<RestoreReport>("docs_restore_project", {
        name: p.name,
        dryRun: true,
      });
      setRestorePreview(report);
      setRestoreTarget(p);
    } catch (e) {
      toast.error(`生成恢复预览失败：${e}`);
    } finally {
      setRestoring(false);
    }
  };

  const confirmRestore = async () => {
    if (!restoreTarget) return;
    setRestoring(true);
    try {
      const report = await invoke<RestoreReport>("docs_restore_project", {
        name: restoreTarget.name,
        dryRun: false,
      });
      toast.success(
        `恢复完成：覆盖 ${report.updated.length} · 改名保留 ${report.renamed.length} · 删除 ${report.deleted.length} · 新增 ${report.added.length}` +
          (report.backup_dir ? `（留底 ${report.backup_dir}）` : "（无变更）")
      );
      setShowRestoreClosed();
      refresh();
    } catch (e) {
      toast.error(`恢复失败：${e}`);
    } finally {
      setRestoring(false);
    }
  };

  const setShowRestoreClosed = () => {
    setRestoreTarget(null);
    setRestorePreview(null);
  };

  // 关联（远端项目 → 本机注册 + 可选立即恢复）
  const openClaim = (row: RemoteProjectRow) => {
    setClaimRow(row);
    setClaimPath(row.suggested_path ?? "");
    setClaimRestoreNow(true);
  };

  const browseClaimPath = async () => {
    try {
      const picked = await openDialog({ directory: true, multiple: false, title: "选择项目目录" });
      if (typeof picked === "string" && picked) {
        setClaimPath(picked);
      }
    } catch (e) {
      toast.error(`打开目录选择器失败：${e}`);
    }
  };

  const confirmClaim = async () => {
    if (!claimRow) return;
    const path = claimPath.trim();
    if (!path) {
      toast.error("请指定项目路径");
      return;
    }
    setClaiming(true);
    try {
      const res = await invoke<{ id: number; report: RestoreReport | null }>(
        "docs_claim_project",
        { name: claimRow.name, path, restoreNow: claimRestoreNow }
      );
      if (res.report) {
        const r = res.report;
        toast.success(
          `已关联 ${claimRow.name} 并完成恢复：覆盖 ${r.updated.length} · 改名保留 ${r.renamed.length} · 删除 ${r.deleted.length} · 新增 ${r.added.length}`
        );
      } else {
        toast.success(`已关联 ${claimRow.name}（清单已继承，路径已回写注册表）`);
      }
      setClaimRow(null);
      refresh();
    } catch (e) {
      toast.error(`关联失败：${e}`);
    } finally {
      setClaiming(false);
    }
  };

  const openDetail = (p: ProjectRecord) => {
    setMenuOpenId(null);
    try {
      setDetailEntries(JSON.parse(p.include_json) as string[]);
    } catch {
      setDetailEntries([]);
    }
    setDetailCustom("");
    setDetailTab("overview");
    setDetailHistTab("sync");
    setDetailFiles(null);
    setDetailVersions(null);
    setDetailSyncHistory(null);
    setDetailRestoreHistory(null);
    setShowDetail(p);
    setShowDetailOpen(true);
  };

  const restoreFromDetail = async (sha: string) => {
    const picked = await openDialog({
      directory: true,
      multiple: false,
      title: `选择导出目录（版本 ${sha} 将作为副本恢复到此处）`,
    });
    if (typeof picked !== "string" || !picked) return;
    try {
      await invoke("docs_restore_version", { sha, targetDir: picked });
      toast.success(`版本 ${sha} 已导出到 ${picked}`);
    } catch (e) {
      toast.error(`恢复失败：${e}`);
    }
  };

  // 懒加载：概览=文件清单；历史=同步/恢复/备份三个子页签各取所需
  useEffect(() => {
    if (!showDetailOpen || !showDetail) return;
    if (detailTab === "overview" && detailFiles === null) {
      invoke<{ path: string; size: number; modified: string }[]>("docs_list_backup_files", {
        name: showDetail.name,
      })
        .then(setDetailFiles)
        .catch((e) => toast.error(`读取文件清单失败：${e}`));
    }
    if (
      detailTab === "history" &&
      detailHistTab === "sync" &&
      detailSyncHistory === null &&
      showDetail
    ) {
      invoke<{ ts: string; added: number; deleted: number; ok: boolean; error: string | null }[]>(
        "docs_get_sync_history",
        { projectId: showDetail.id }
      )
        .then(setDetailSyncHistory)
        .catch((e) => toast.error(`读取同步历史失败：${e}`));
    }
    if (detailTab === "history" && detailHistTab === "restore" && detailRestoreHistory === null) {
      invoke<{ ts: string; kind: string; message: string }[]>("docs_restore_history", {
        name: showDetail.name,
      })
        .then(setDetailRestoreHistory)
        .catch((e) => toast.error(`读取恢复历史失败：${e}`));
    }
    if (detailTab === "history" && detailHistTab === "backup" && detailVersions === null) {
      invoke<{ sha: string; message: string; author: string; time: string }[]>("docs_list_versions")
        .then(setDetailVersions)
        .catch((e) => toast.error(`读取备份历史失败：${e}`));
    }
  }, [
    detailTab,
    detailHistTab,
    showDetailOpen,
    showDetail,
    detailFiles,
    detailVersions,
    detailSyncHistory,
    detailRestoreHistory,
  ]);

  const toggleDetailEntry = (entry: string) => {
    setDetailEntries((prev) =>
      prev.includes(entry) ? prev.filter((e) => e !== entry) : [...prev, entry]
    );
  };

  const addDetailCustom = () => {
    const entry = detailCustom.trim().replace(/\\/g, "/");
    if (!entry || detailEntries.includes(entry)) {
      setDetailCustom("");
      return;
    }
    setDetailEntries((prev) => [...prev, entry]);
    setDetailCustom("");
  };

  const applyDetail = async () => {
    if (!showDetail) return;
    if (detailEntries.length === 0) {
      toast.error("请至少选择一个同步条目");
      return;
    }
    try {
      await invoke("docs_set_project_include", {
        id: showDetail.id,
        includeJson: JSON.stringify(detailEntries),
      });
      await invoke("docs_sync_one", { id: showDetail.id });
      toast.success("清单已更新并完成同步");
      setShowDetailOpen(false);
      refresh();
    } catch (e) {
      toast.error(`操作失败：${e}`);
    }
  };

  const handleRemove = async () => {
    if (!showRemove) return;
    try {
      await invoke("docs_remove_project", { id: showRemove.id });
      toast.success(`已移除 ${showRemove.name}（备份仓历史快照保留）`);
      setShowRemove(null);
      refresh();
    } catch (e) {
      toast.error(`移除失败：${e}`);
    }
  };

  const handleToggle = async (p: ProjectRecord) => {
    try {
      await invoke("docs_set_project_enabled", { id: p.id, enabled: !p.enabled });
      refresh();
    } catch (e) {
      toast.error(`操作失败：${e}`);
    }
  };

  return (
    <div
      className="flex h-full flex-col gap-6 overflow-y-auto p-6"
      onClick={() => setMenuOpenId(null)}
    >
      {/* 页头 */}
      <div className="flex items-center justify-between">
        <div>
          <h1 className="text-xl font-semibold text-[var(--color-text-primary)]">备份中心</h1>
          <p className="mt-1 text-sm text-[var(--color-text-secondary)]">
            备份目标：{settings.vault_path || "未配置"}
            {bk?.remote ? ` · 远端已配置` : " · 未配置远端（本地文件夹）"}
          </p>
        </div>
        <div className="flex items-center gap-2">
          <button
            onClick={() => navigate("/settings")}
            className="inline-flex items-center gap-1.5 rounded-lg border border-[var(--color-border)] px-3 py-2 text-sm hover:bg-[var(--color-surface-hover)]"
          >
            <Settings2 size={15} /> 设置
          </button>
          <button
            onClick={handleSyncNow}
            disabled={syncing}
            className="inline-flex items-center gap-1.5 rounded-lg bg-[var(--color-accent-dark)] px-3 py-2 text-sm text-white hover:bg-[var(--color-accent)] disabled:opacity-50"
          >
            <RefreshCw size={15} className={syncing ? "animate-spin" : ""} />
            {syncing ? "同步中…" : "立即同步"}
          </button>
          <button
            onClick={() => setShowAdd(true)}
            className="inline-flex items-center gap-1.5 rounded-lg border border-[var(--color-border)] px-3 py-2 text-sm hover:bg-[var(--color-surface-hover)]"
          >
            <Plus size={15} /> 导入项目
          </button>
        </div>
      </div>

      {/* 状态条：同步（每项目）与备份（整个备份仓 → 远端）分开展示 */}
      <div className="flex flex-wrap items-center gap-x-4 gap-y-1 rounded-lg border border-[var(--color-border)] bg-[var(--color-surface)] px-4 py-2 text-sm text-[var(--color-text-secondary)]">
        <span className="flex items-center gap-2">
          <Clock size={14} />
          自动同步：{settings.auto_mode ? "开启" : "关闭"} · 间隔 {settings.interval_minutes} 分钟
        </span>
        <span className="text-xs text-[var(--color-text-muted)]">
          📦 备份：
          {bk?.remote
            ? `上次备份 ${bk.last_backup ?? "—"} · ${
                bk.push_status === "pushed"
                  ? "已推送"
                  : bk.push_status === "failed"
                    ? "推送失败"
                    : "仅本地 commit"
              }`
            : "未配置远端，无此步骤（到\"备份\"页配置）"}
        </span>
      </div>

      {/* 项目卡片 */}
      {projects.length === 0 ? (
        <div className="flex flex-1 flex-col items-center justify-center gap-3 rounded-xl border border-dashed border-[var(--color-border)] py-16 text-[var(--color-text-secondary)]">
          <Archive size={36} className="opacity-40" />
          <p>还没有导入任何项目</p>
          <button
            onClick={() => setShowAdd(true)}
            className="inline-flex items-center gap-1.5 rounded-lg bg-[var(--color-accent-dark)] px-3 py-2 text-sm text-white hover:bg-[var(--color-accent)]"
          >
            <Plus size={15} /> 导入第一个项目
          </button>
        </div>
      ) : (
        <div className="grid grid-cols-1 gap-4 md:grid-cols-2 xl:grid-cols-3">
          {projects.map((p) => {
            const st = states[p.id];
            const failed = st?.push_status === "failed";
            return (
              <div
                key={p.id}
                onClick={() => openDetail(p)}
                className="group relative cursor-pointer flex flex-col rounded-xl border border-[var(--color-border-subtle)] bg-[var(--color-surface)] shadow-[var(--shadow-card)] transition-all hover:-translate-y-px hover:border-[var(--color-border)] hover:shadow-[var(--shadow-card-hover)]"
              >
                {/* 头部：启用圆点 + 名称 + "…"菜单 + 开关 */}
                <div className="flex items-center gap-2.5 px-3.5 pb-1.5 pt-3">
                  <span
                    title={p.enabled ? "已启用" : "已停用"}
                    className={`h-2 w-2 shrink-0 rounded-full ${
                      p.enabled
                        ? "bg-[var(--color-accent-light)] shadow-[0_0_0_3px_var(--color-accent-bg)]"
                        : "bg-[var(--color-surface-active)]"
                    }`}
                  />
                  <h3
                    className="min-w-0 flex-1 truncate text-[14px] font-semibold text-[var(--color-text-primary)] group-hover:text-[var(--color-accent-light)]"
                    title={p.name}
                  >
                    {p.name}
                  </h3>
                  <div className="relative shrink-0 opacity-0 transition-opacity group-hover:opacity-100">
                    <button
                      title="更多操作"
                      aria-label="更多操作"
                      onClick={(e) => {
                        e.stopPropagation();
                        setMenuOpenId(menuOpenId === p.id ? null : p.id);
                      }}
                      className="flex h-5 w-5 items-center justify-center rounded-md text-[var(--color-text-muted)] hover:bg-[var(--color-surface-hover)] hover:text-[var(--color-text-secondary)]"
                    >
                      <MoreHorizontal size={14} />
                    </button>
                    {menuOpenId === p.id && (
                      <div className="absolute right-0 top-full z-30 mt-1 min-w-[176px] rounded-lg border border-[var(--color-border)] bg-[var(--color-surface)] p-1 shadow-lg">
                        {p.enabled && (
                          <button
                            onClick={(e) => {
                              e.stopPropagation();
                              setMenuOpenId(null);
                              handleSyncOne(p);
                            }}
                            className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] text-[var(--color-text-secondary)] hover:bg-[var(--color-surface-hover)]"
                          >
                            <RefreshCw size={13} className="opacity-70" /> 立即同步此项目
                          </button>
                        )}
                        <button
                          onClick={(e) => {
                            e.stopPropagation();
                            setMenuOpenId(null);
                            if (!restoring) openRestore(p);
                          }}
                          className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] text-[var(--color-text-secondary)] hover:bg-[var(--color-surface-hover)]"
                        >
                          <Download size={13} className="opacity-70" /> 恢复（以远端为准）
                        </button>
                        <button
                          onClick={(e) => {
                            e.stopPropagation();
                            setMenuOpenId(null);
                            setShowRemove(p);
                          }}
                          className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] text-[var(--color-danger)] hover:bg-[var(--color-danger-bg)]"
                        >
                          <X size={13} className="opacity-70" /> 移除（快照保留）
                        </button>
                      </div>
                    )}
                  </div>
                  <ToggleSwitch
                    checked={p.enabled}
                    onChange={() => handleToggle(p)}
                    title={p.enabled ? "停用：暂停此项目的自动同步" : "启用：恢复此项目的自动同步"}
                  />
                </div>
                {/* 主体：路径 + 清单 + 错误 */}
                <div className="px-3.5 pb-3">
                  <p className="truncate text-[12px] text-[var(--color-text-muted)]" title={p.repo_path}>
                    {p.repo_path}
                  </p>
                  <div className="mt-2 flex flex-wrap gap-1.5">
                    {((): string[] => {
                      try {
                        return JSON.parse(p.include_json) as string[];
                      } catch {
                        return [];
                      }
                    })().map((c) => (
                      <span
                        key={c}
                        className="rounded-full border border-[var(--color-border-subtle)] bg-[var(--color-surface-hover)] px-2 py-0.5 font-mono text-[11px] text-[var(--color-text-tertiary)]"
                      >
                        {c}
                      </span>
                    ))}
                  </div>
                  {st?.last_error && (
                    <p className="mt-2 line-clamp-2 rounded-md bg-red-500/10 px-2 py-1 text-xs text-red-500">
                      {st.last_error}
                    </p>
                  )}
                </div>
                {/* 页脚 */}
                <div className="mt-auto flex items-center justify-between gap-2 border-t border-[var(--color-border-faint)] px-3.5 py-2.5">
                  <span className="min-w-0 truncate text-[12px] text-[var(--color-text-muted)]">
                    上次同步：{st?.last_sync ?? "—"} · 变更：
                    {st ? `+${st.added}/-${st.deleted}` : "—"}
                  </span>
                  {failed ? (
                    <span className="inline-flex shrink-0 items-center gap-1 rounded-full border border-red-500/30 bg-red-500/10 px-2 py-0.5 text-xs text-red-500">
                      <XCircle size={12} /> 失败
                    </span>
                  ) : (
                    <span className="inline-flex shrink-0 items-center gap-1 rounded-full border border-[var(--color-accent-border)] bg-[var(--color-accent-bg)] px-2 py-0.5 text-xs text-[var(--color-accent)]">
                      <CheckCircle2 size={12} /> 正常
                    </span>
                  )}
                </div>
              </div>
            );
          })}
        </div>
      )}

      {/* 未关联项目：远端有、本机没注册（虚线灰卡，不参与本机同步） */}
      {remoteProjects.some((r) => !r.claimed) && (
        <div className="mt-5">
          <p className="mb-2 text-[12px] text-[var(--color-text-muted)]">
            未关联项目（远端备份里有、本机未注册）
          </p>
          <div className="grid grid-cols-1 gap-4 opacity-80 md:grid-cols-2 xl:grid-cols-3">
            {remoteProjects
              .filter((r) => !r.claimed)
              .map((r) => (
                <div
                  key={r.name}
                  className="flex flex-col rounded-xl border border-dashed border-[var(--color-border)] bg-[var(--color-surface)]"
                >
                  <div className="flex items-center gap-2.5 px-3.5 pb-1.5 pt-3">
                    <span className="h-2 w-2 shrink-0 rounded-full bg-[var(--color-surface-active)]" />
                    <h3
                      className="min-w-0 flex-1 truncate text-[14px] font-semibold text-[var(--color-text-muted)]"
                      title={r.name}
                    >
                      {r.name}
                      <span className="ml-2 inline-flex shrink-0 items-center whitespace-nowrap rounded-full border border-[var(--color-border)] px-2 py-0 align-middle text-[11px] font-normal text-[var(--color-text-muted)]">
                        未关联
                      </span>
                    </h3>
                    <button
                      onClick={() => openClaim(r)}
                      className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-[var(--color-border)] px-2.5 py-1.5 text-xs hover:bg-[var(--color-surface-hover)]"
                    >
                      <Link2 size={12} /> 关联
                    </button>
                  </div>
                  <div className="px-3.5 pb-3">
                    <div className="flex flex-wrap gap-1.5">
                      {r.include.map((c) => (
                        <span
                          key={c}
                          className="rounded-full border border-[var(--color-border-subtle)] bg-[var(--color-surface-hover)] px-2 py-0.5 font-mono text-[11px] text-[var(--color-text-tertiary)]"
                        >
                          {c}
                        </span>
                      ))}
                    </div>
                    {r.origin_paths.length > 0 && (
                      <p
                        className="mt-2 truncate text-[12px] text-[var(--color-text-muted)]"
                        title={r.origin_paths.join(" · ")}
                      >
                        本机未注册 · 远端见过路径 {r.origin_paths[0]}
                        {r.origin_paths.length > 1 && ` 等 ${r.origin_paths.length} 个`}
                      </p>
                    )}
                  </div>
                  <div className="mt-auto flex items-center justify-between gap-2 border-t border-[var(--color-border-faint)] px-3.5 py-2.5">
                    <span className="text-[12px] text-[var(--color-text-muted)]">不参与本机同步</span>
                    <span className="shrink-0 text-[12px] text-[var(--color-text-muted)]">
                      远端最后备份 {r.last_remote_time ? r.last_remote_time.replace("T", " ").slice(0, 16) : "—"}
                    </span>
                  </div>
                </div>
              ))}
          </div>
        </div>
      )}

      {/* 注册对话框 */}
      {showAdd && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50">
          <div className="w-[560px] rounded-xl border border-[var(--color-border)] bg-[var(--color-surface)] p-6">
            <h2 className="text-lg font-semibold">导入项目</h2>
            <div className="mt-4 space-y-3">
              <label className="block text-sm">
                <span className="text-[var(--color-text-secondary)]">项目路径</span>
                <div className="mt-1 flex gap-2">
                  <input
                    value={formPath}
                    onChange={(e) => setFormPath(e.target.value)}
                    placeholder="例如 D:\github\docs-backup-manager"
                    className="w-full rounded-lg border border-[var(--color-border)] bg-transparent px-3 py-2 text-sm outline-none focus:border-blue-500"
                  />
                  <button
                    type="button"
                    onClick={browsePath}
                    className="inline-flex shrink-0 items-center gap-1.5 rounded-lg border border-[var(--color-border)] px-3 py-2 text-sm hover:bg-[var(--color-surface-hover)]"
                  >
                    <FolderOpen size={14} /> 浏览
                  </button>
                </div>
              </label>
              <label className="block text-sm">
                <span className="text-[var(--color-text-secondary)]">项目名（备份落点子目录名，留空自动取文件夹名）</span>
                <input
                  value={formName}
                  onChange={(e) => setFormName(e.target.value)}
                  placeholder={formPath.trim() ? basenameOf(formPath.trim()) : "例如 docs-backup-manager"}
                  className="mt-1 w-full rounded-lg border border-[var(--color-border)] bg-transparent px-3 py-2 text-sm outline-none focus:border-blue-500"
                />
              </label>
              <div className="text-sm">
                <span className="text-[var(--color-text-secondary)]">同步清单（勾选常用条目，或添加自定义条目）</span>
                <div className="mt-1.5 flex flex-wrap gap-x-4 gap-y-1.5">
                  {PRESET_ENTRIES.map((entry) => (
                    <label key={entry} className="flex items-center gap-1.5 font-mono text-xs">
                      <input
                        type="checkbox"
                        checked={includeEntries.includes(entry)}
                        onChange={() => toggleEntry(entry)}
                      />
                      {entry}
                    </label>
                  ))}
                </div>
                <div className="mt-2 flex gap-2">
                  <input
                    value={customEntry}
                    onChange={(e) => setCustomEntry(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        e.preventDefault();
                        addCustomEntry();
                      }
                    }}
                    placeholder="自定义条目，如 src/api-specs/"
                    className="w-full rounded-lg border border-[var(--color-border)] bg-transparent px-3 py-1.5 text-xs outline-none focus:border-blue-500"
                  />
                  <button
                    type="button"
                    onClick={addCustomEntry}
                    className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-[var(--color-border)] px-2.5 py-1.5 text-xs hover:bg-[var(--color-surface-hover)]"
                  >
                    <Plus size={12} /> 添加
                  </button>
                  <button
                    type="button"
                    onClick={() => openEntryBrowser("form")}
                    className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-[var(--color-border)] px-2.5 py-1.5 text-xs hover:bg-[var(--color-surface-hover)]"
                  >
                    <FolderOpen size={12} /> 浏览目录
                  </button>
                </div>
                <div className="mt-2 flex flex-wrap gap-1.5">
                  {includeEntries.map((entry) => (
                    <span
                      key={entry}
                      className="inline-flex items-center gap-1 rounded-full bg-[var(--color-surface-hover)] px-2 py-0.5 font-mono text-xs"
                    >
                      {entry}
                      <button
                        type="button"
                        onClick={() => toggleEntry(entry)}
                        className="text-[var(--color-text-secondary)] hover:text-red-500"
                      >
                        <X size={11} />
                      </button>
                    </span>
                  ))}
                  {includeEntries.length === 0 && (
                    <span className="text-xs text-red-500">清单为空，请至少选择一个条目</span>
                  )}
                </div>
              </div>
              <div className="rounded-lg bg-[var(--color-surface-hover)] p-3 text-xs text-[var(--color-text-secondary)]">
                落点：backup/&lt;项目名&gt;/（镜像同步，目标多余文件将被删除）；项目里暂不存在的条目会在同步时自动跳过。
              </div>
            </div>
            <div className="mt-5 flex justify-end gap-2">
              <button
                onClick={openPreview}
                className="inline-flex items-center gap-1.5 rounded-lg border border-[var(--color-border)] px-3 py-2 text-sm hover:bg-[var(--color-surface-hover)]"
              >
                <FolderOpen size={14} /> 预览同步映射
              </button>
              <button onClick={handleAdd} className="rounded-lg bg-[var(--color-accent-dark)] px-4 py-2 text-sm text-white hover:bg-[var(--color-accent)]">
                确认导入并首次同步
              </button>
              <button
                onClick={() => setShowAdd(false)}
                className="rounded-lg px-3 py-2 text-sm text-[var(--color-text-secondary)] hover:bg-[var(--color-surface-hover)]"
              >
                取消
              </button>
            </div>
          </div>
        </div>
      )}

      {/* 同步清单"从目录选择"对话框 */}
      {entryBrowser && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50">
          <div className="flex max-h-[70vh] w-[440px] flex-col rounded-xl border border-[var(--color-border)] bg-[var(--color-surface)] p-5">
            <h2 className="text-base font-semibold">从项目目录选择同步条目</h2>
            <p className="mt-1 truncate font-mono text-xs text-[var(--color-text-muted)]" title={entryBrowser.repoPath}>
              {entryBrowser.repoPath}
            </p>
            <div className="mt-3 min-h-0 flex-1 overflow-y-auto rounded-lg border border-[var(--color-border)]">
              {browserLoading && (
                <p className="p-3 text-xs text-[var(--color-text-secondary)]">读取目录中…</p>
              )}
              {!browserLoading && browserEntries?.length === 0 && (
                <p className="p-3 text-xs text-[var(--color-text-secondary)]">目录为空</p>
              )}
              {browserEntries?.map((en) => {
                const current =
                  entryBrowser.target === "form" ? includeEntries : detailEntries;
                const inList = current.includes(en.name);
                return (
                  <label
                    key={en.name}
                    className="flex cursor-pointer items-center gap-2 px-3 py-1.5 font-mono text-xs hover:bg-[var(--color-surface-hover)]"
                  >
                    <input
                      type="checkbox"
                      disabled={inList}
                      checked={inList || browserPicked.includes(en.name)}
                      onChange={() => toggleBrowserPicked(en.name)}
                    />
                    {en.is_dir ? (
                      <Folder size={13} className="shrink-0 text-[var(--color-accent)]" />
                    ) : (
                      <FileText size={13} className="shrink-0 text-[var(--color-text-secondary)]" />
                    )}
                    <span className="truncate">{en.name}</span>
                    {inList && (
                      <span className="ml-auto shrink-0 text-[10px] text-[var(--color-text-muted)]">
                        已在清单
                      </span>
                    )}
                  </label>
                );
              })}
            </div>
            <div className="mt-4 flex justify-end gap-2">
              <button
                onClick={() => setEntryBrowser(null)}
                className="rounded-lg px-3 py-2 text-sm text-[var(--color-text-secondary)] hover:bg-[var(--color-surface-hover)]"
              >
                取消
              </button>
              <button
                onClick={confirmEntryBrowser}
                className="rounded-lg bg-[var(--color-accent-dark)] px-4 py-2 text-sm text-white hover:bg-[var(--color-accent)]"
              >
                添加所选条目{browserPicked.length > 0 ? `（${browserPicked.length}）` : ""}
              </button>
            </div>
          </div>
        </div>
      )}

      {/* 预览对话框 */}
      {showPreview && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50">
          <div className="w-[640px] rounded-xl border border-[var(--color-border)] bg-[var(--color-surface)] p-6">
            <h2 className="text-lg font-semibold">同步映射预览（dry-run）</h2>
            <table className="mt-4 w-full text-xs">
              <thead className="text-[var(--color-text-secondary)]">
                <tr className="border-b border-[var(--color-border)] text-left">
                  <th className="py-2">源</th>
                  <th className="py-2">落点</th>
                  <th className="py-2 text-right">目标现存文件</th>
                </tr>
              </thead>
              <tbody>
                {previewRows.map((r) => (
                  <tr key={r.entry} className="border-b border-[var(--color-border)]/50">
                    <td className="py-2 pr-2 font-mono">{r.src}</td>
                    <td className="py-2 pr-2 font-mono">{r.dst}</td>
                    <td className="py-2 text-right">{r.dstExistingFiles}</td>
                  </tr>
                ))}
              </tbody>
            </table>
            <div className="mt-5 flex justify-end">
              <button
                onClick={() => setShowPreview(false)}
                className="rounded-lg px-4 py-2 text-sm text-[var(--color-text-secondary)] hover:bg-[var(--color-surface-hover)]"
              >
                关闭
              </button>
            </div>
          </div>
        </div>
      )}

      {/* 恢复确认对话框（备份目录 → 项目目录，dry-run 预览） */}
      {restoreTarget && restorePreview && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50">
          <div className="w-[640px] rounded-xl border border-[var(--color-border)] bg-[var(--color-surface)] p-6">
            <h2 className="text-lg font-semibold">恢复「{restoreTarget.name}」</h2>
            <p className="mt-2 text-[13px] text-[var(--color-text-secondary)]">
              把备份目录中该项目的最新内容写回本机项目目录。方向：
              <span className="font-mono">备份目录 → 项目目录</span>，<b>以远端为准</b>。
            </p>
            <div className="mt-3 grid grid-cols-[72px_1fr] gap-x-3 gap-y-1 text-xs">
              <span className="text-[var(--color-text-muted)]">项目路径</span>
              <span className="truncate font-mono text-[12px]" title={restorePreview.target}>
                {restorePreview.target}
              </span>
              <span className="text-[var(--color-text-muted)]">留底位置</span>
              <span className="truncate font-mono text-[12px]">
                {restorePreview.target}.pre-restore-&lt;时间戳&gt;/
              </span>
            </div>
            <p className="mt-4 text-sm font-medium">将发生的变更预览（已拉取远端并比对，只展示不裁决）</p>
            <div className="mt-1.5 max-h-[280px] overflow-y-auto">
              <table className="w-full text-xs">
                <thead className="text-[var(--color-text-secondary)]">
                  <tr className="border-b border-[var(--color-border)] text-left">
                    <th className="w-16 py-1.5">动作</th>
                    <th className="py-1.5">文件</th>
                    <th className="w-40 py-1.5">说明</th>
                  </tr>
                </thead>
                <tbody>
                  {restorePreview.updated.map((rel) => (
                    <tr key={`u-${rel}`} className="border-b border-[var(--color-border)]/50">
                      <td className="py-1.5 text-[var(--color-accent)]">覆盖</td>
                      <td className="py-1.5 pr-2 font-mono">{rel}</td>
                      <td className="py-1.5 text-[var(--color-text-muted)]">本地落后于远端</td>
                    </tr>
                  ))}
                  {restorePreview.renamed.map(([from, to]) => (
                    <tr key={`r-${from}`} className="border-b border-[var(--color-border)]/50">
                      <td className="py-1.5 text-amber-500">改名保留</td>
                      <td className="py-1.5 pr-2 font-mono">
                        {from} → {to.split("/").pop()}
                      </td>
                      <td className="py-1.5 text-[var(--color-text-muted)]">本机可能有修改，原文件改名保留</td>
                    </tr>
                  ))}
                  {restorePreview.deleted.map((rel) => (
                    <tr key={`d-${rel}`} className="border-b border-[var(--color-border)]/50">
                      <td className="py-1.5 text-red-500">删除</td>
                      <td className="py-1.5 pr-2 font-mono">{rel}</td>
                      <td className="py-1.5 text-[var(--color-text-muted)]">远端已删除（留底可找回）</td>
                    </tr>
                  ))}
                  {restorePreview.added.map((rel) => (
                    <tr key={`a-${rel}`} className="border-b border-[var(--color-border)]/50">
                      <td className="py-1.5 text-blue-500">新增</td>
                      <td className="py-1.5 pr-2 font-mono">{rel}</td>
                      <td className="py-1.5 text-[var(--color-text-muted)]">仅远端有</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            <p className="mt-3 rounded-lg bg-[var(--color-surface-hover)] p-2.5 text-xs text-[var(--color-text-secondary)]">
              恢复前受影响条目会整体留底；恢复后以 toast 报告"覆盖 N · 改名 N · 删除 N · 新增 N"。历史版本另存式恢复仍在"历史"页签。
            </p>
            <div className="mt-4 flex justify-end gap-2">
              <button
                onClick={setShowRestoreClosed}
                className="rounded-lg px-4 py-2 text-sm text-[var(--color-text-secondary)] hover:bg-[var(--color-surface-hover)]"
              >
                取消
              </button>
              <button
                onClick={confirmRestore}
                disabled={restoring}
                className="rounded-lg bg-[var(--color-accent-dark)] px-4 py-2 text-sm whitespace-nowrap text-white hover:bg-[var(--color-accent)] disabled:opacity-50"
              >
                {restoring ? "恢复中…" : "开始恢复"}
              </button>
            </div>
          </div>
        </div>
      )}

      {/* 关联项目对话框（新设备接入向导） */}
      {claimRow && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50">
          <div className="w-[560px] rounded-xl border border-[var(--color-border)] bg-[var(--color-surface)] p-6">
            <h2 className="text-lg font-semibold">关联「{claimRow.name}」</h2>
            <p className="mt-2 text-[13px] text-[var(--color-text-secondary)]">
              远端备份中有此项目，本机尚未注册。关联后：继承远端同步清单（
              <span className="font-mono">{claimRow.include.join(" · ") || "默认清单"}</span>
              ）并可立即恢复到本机。
            </p>
            <label className="mt-4 block text-sm">
              <span className="text-[var(--color-text-secondary)]">
                {claimRow.suggested_path
                  ? "项目路径（已按原路径自动探测到，可修改）"
                  : "项目路径（原路径在本机不存在，请手动指定）"}
              </span>
              <div className="mt-1 flex items-center gap-2">
                <input
                  value={claimPath}
                  onChange={(e) => setClaimPath(e.target.value)}
                  placeholder="例如 D:\\github\\ai-notes"
                  className="w-full rounded-lg border border-[var(--color-border)] bg-transparent px-3 py-2 font-mono text-[12px] outline-none focus:border-blue-500"
                />
                <button
                  type="button"
                  onClick={browseClaimPath}
                  className="inline-flex shrink-0 items-center gap-1.5 rounded-lg border border-[var(--color-border)] px-3 py-2 text-sm hover:bg-[var(--color-surface-hover)]"
                >
                  <FolderOpen size={14} /> 浏览
                </button>
                <span
                  className={`inline-flex shrink-0 items-center whitespace-nowrap rounded-full border px-2 py-0.5 text-xs ${
                    claimPath.trim() && claimPath.trim() === (claimRow.suggested_path ?? "")
                      ? "border-[var(--color-accent-border)] bg-[var(--color-accent-bg)] text-[var(--color-accent)]"
                      : "border-[var(--color-border)] text-[var(--color-text-muted)]"
                  }`}
                >
                  {claimPath.trim() && claimPath.trim() === (claimRow.suggested_path ?? "")
                    ? "✓ 探测到"
                    : "手动指定"}
                </span>
              </div>
            </label>
            <p className="mt-2 text-xs text-[var(--color-text-secondary)]">
              {claimRow.suggested_path
                ? "远端注册表里其他设备用过此路径且本机存在——默认填入，仍可改成其他文件夹；改完的路径同样会回写注册表。"
                : "确认后新路径会回写远端注册表（origin_paths 追加去重），其他设备两种路径都能自动探测。"}
            </p>
            <label className="mt-4 flex items-center justify-between text-sm">
              <span>关联后立即恢复到该路径（推荐，关联即恢复）</span>
              <ToggleSwitch checked={claimRestoreNow} onChange={() => setClaimRestoreNow((v) => !v)} />
            </label>
            <p className="mt-3 rounded-lg bg-[var(--color-surface-hover)] p-2.5 text-xs text-[var(--color-text-secondary)]">
              继承的同步清单可随时在项目详情里修改；恢复遵循"以远端为准 + 冲突改名保留 + 受影响条目留底"规则。不立即恢复时，请先确认本机内容是旧版本再手动同步，避免旧内容覆盖远端。
            </p>
            <div className="mt-4 flex justify-end gap-2">
              <button
                onClick={() => setClaimRow(null)}
                className="rounded-lg px-4 py-2 text-sm text-[var(--color-text-secondary)] hover:bg-[var(--color-surface-hover)]"
              >
                取消
              </button>
              <button
                onClick={confirmClaim}
                disabled={claiming}
                className="rounded-lg bg-[var(--color-accent-dark)] px-4 py-2 text-sm whitespace-nowrap text-white hover:bg-[var(--color-accent)] disabled:opacity-50"
              >
                {claiming ? "关联中…" : claimRestoreNow ? "关联并恢复" : "仅关联"}
              </button>
            </div>
          </div>
        </div>
      )}

      {/* 项目详情抽屉（右侧滑出，与设计稿一致） */}
      <div
        className={`fixed inset-0 z-40 bg-black/40 transition-opacity duration-200 ${
          showDetailOpen ? "opacity-100" : "pointer-events-none opacity-0"
        }`}
        onClick={() => setShowDetailOpen(false)}
      />
      <div
        className={`fixed inset-y-0 right-0 z-50 flex w-[620px] max-w-[92vw] flex-col border-l border-[var(--color-border)] bg-[var(--color-surface)] shadow-2xl transition-transform duration-200 ${
          showDetailOpen ? "translate-x-0" : "translate-x-full"
        }`}
      >
        {showDetail && (
          <>
            <div className="flex items-start justify-between border-b border-[var(--color-border-subtle)] px-6 py-4">
              <h2 className="text-lg font-semibold">
                {showDetail.name}
                <span
                  className={`ml-2 inline-flex items-center rounded-full px-2 py-0.5 align-middle text-xs ${
                    showDetail.enabled
                      ? "border border-[var(--color-accent-border)] bg-[var(--color-accent-bg)] text-[var(--color-accent)]"
                      : "border border-[var(--color-border)] text-[var(--color-text-muted)]"
                  }`}
                >
                  {showDetail.enabled ? "已启用" : "已停用"}
                </span>
              </h2>
              <button
                onClick={() => setShowDetailOpen(false)}
                className="rounded-md p-1.5 text-[var(--color-text-muted)] hover:bg-[var(--color-surface-hover)] hover:text-[var(--color-text-secondary)]"
              >
                <X size={16} />
              </button>
            </div>
            <div className="border-b border-[var(--color-border-subtle)] px-6 py-2">
              <div className="inline-flex rounded-lg border border-[var(--color-border-subtle)] p-0.5">
                {(["overview", "history"] as const).map((t) => (
                  <button
                    key={t}
                    onClick={() => setDetailTab(t)}
                    className={`rounded-md px-3.5 py-1.5 text-[13px] ${
                      detailTab === t
                        ? "bg-[var(--color-surface-active)] text-[var(--color-text-secondary)]"
                        : "text-[var(--color-text-muted)] hover:text-[var(--color-text-tertiary)]"
                    }`}
                  >
                    {t === "overview" ? "概览" : "历史"}
                  </button>
                ))}
              </div>
            </div>
            <div className="flex-1 overflow-y-auto px-6 py-4">
            {detailTab === "overview" && (
            <>
            {(() => {
              const st = states[showDetail.id];
              return (
                <div className="mt-3 grid grid-cols-[96px_1fr] gap-x-4 gap-y-1.5 text-[13px]">
                  <span className="text-[var(--color-text-muted)]">项目路径</span>
                  <span className="truncate font-mono text-[12px] text-[var(--color-text-secondary)]" title={showDetail.repo_path}>
                    {showDetail.repo_path}
                  </span>
                  <span className="text-[var(--color-text-muted)]">上次同步</span>
                  <span className="text-[var(--color-text-secondary)]">{st?.last_sync ?? "—"}</span>
                  <span className="text-[var(--color-text-muted)]">本轮变更</span>
                  <span className="text-[var(--color-text-secondary)]">
                    {st ? `+${st.added} / -${st.deleted}` : "—"}
                  </span>
                  <span className="text-[var(--color-text-muted)]">落点</span>
                  <span className="truncate font-mono text-[12px] text-[var(--color-text-muted)]">
                    backup/{showDetail.name}/
                  </span>
                </div>
              );
            })()}
            {states[showDetail.id]?.last_error && (
              <p className="mt-2 rounded-md bg-red-500/10 px-2 py-1 text-xs text-red-500">
                {states[showDetail.id]!.last_error}
              </p>
            )}
            <div className="mt-4 text-sm">
              <span className="text-[var(--color-text-secondary)]">
                同步清单（可编辑，应用后自动同步一次）
              </span>
              <div className="mt-1.5 flex flex-wrap gap-x-4 gap-y-1.5">
                {PRESET_ENTRIES.map((entry) => (
                  <label key={entry} className="flex items-center gap-1.5 font-mono text-xs">
                    <input
                      type="checkbox"
                      checked={detailEntries.includes(entry)}
                      onChange={() => toggleDetailEntry(entry)}
                    />
                    {entry}
                  </label>
                ))}
              </div>
              <div className="mt-2 flex gap-2">
                <input
                  value={detailCustom}
                  onChange={(e) => setDetailCustom(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      addDetailCustom();
                    }
                  }}
                  placeholder="自定义条目，如 src/api-specs/"
                  className="w-full rounded-lg border border-[var(--color-border)] bg-transparent px-3 py-1.5 text-xs outline-none focus:border-[var(--color-accent)]"
                />
                <button
                  type="button"
                  onClick={addDetailCustom}
                  className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-[var(--color-border)] px-2.5 py-1.5 text-xs hover:bg-[var(--color-surface-hover)]"
                >
                  <Plus size={12} /> 添加
                </button>
                <button
                  type="button"
                  onClick={() => openEntryBrowser("detail")}
                  className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-[var(--color-border)] px-2.5 py-1.5 text-xs hover:bg-[var(--color-surface-hover)]"
                >
                  <FolderOpen size={12} /> 浏览目录
                </button>
              </div>
              <div className="mt-2 flex flex-wrap gap-1.5">
                {detailEntries.map((entry) => (
                  <span
                    key={entry}
                    className="inline-flex items-center gap-1 rounded-full border border-[var(--color-accent-border)] bg-[var(--color-accent-bg)] px-2 py-0.5 font-mono text-xs text-[var(--color-accent)]"
                  >
                    {entry}
                    <button
                      type="button"
                      onClick={() => toggleDetailEntry(entry)}
                      className="opacity-60 hover:text-red-500 hover:opacity-100"
                    >
                      <X size={11} />
                    </button>
                  </span>
                ))}
                {detailEntries.length === 0 && (
                  <span className="text-xs text-red-500">清单为空，请至少选择一个条目</span>
                )}
              </div>
              <div className="mt-3 flex justify-end">
                <button
                  onClick={applyDetail}
                  className="rounded-lg bg-[var(--color-accent-dark)] px-4 py-2 text-sm text-white hover:bg-[var(--color-accent)]"
                >
                  应用并同步
                </button>
              </div>
            </div>

            <div className="mt-4">
              <div className="text-sm text-[var(--color-text-secondary)]">
                备份文件（backup/{showDetail.name}/）
              </div>
              {detailFiles === null ? (
                <p className="py-6 text-center text-[13px] text-[var(--color-text-muted)]">加载中…</p>
              ) : detailFiles.length === 0 ? (
                <div className="mt-1.5 rounded-md border border-dashed border-[var(--color-border-subtle)] py-6 text-center text-[13px] text-[var(--color-text-muted)]">
                  还没有同步内容。回备份中心点一次"立即同步"后这里会列出文件。
                </div>
              ) : (
                <div className="mt-1.5 space-y-1">
                  {detailFiles.map((f) => (
                    <div
                      key={f.path}
                      className="flex items-center justify-between gap-3 rounded-md border border-[var(--color-border-subtle)] bg-[var(--color-bg-secondary)] px-3 py-1.5"
                    >
                      <span
                        className="min-w-0 truncate font-mono text-[12px] text-[var(--color-text-secondary)]"
                        title={f.path}
                      >
                        {f.path}
                      </span>
                      <span className="shrink-0 text-[11px] text-[var(--color-text-faint)]">
                        {(f.size / 1024).toFixed(1)} KB · {f.modified}
                      </span>
                    </div>
                  ))}
                </div>
              )}
            </div>
            </>
            )}

            {detailTab === "history" && (
              <>
                <div className="mt-1 inline-flex rounded-lg border border-[var(--color-border-subtle)] p-0.5">
                  {(["sync", "restore", "backup"] as const).map((t) => (
                    <button
                      key={t}
                      onClick={() => setDetailHistTab(t)}
                      className={`rounded-md px-3 py-1 text-[12px] ${
                        detailHistTab === t
                          ? "bg-[var(--color-surface-active)] text-[var(--color-text-secondary)]"
                          : "text-[var(--color-text-muted)] hover:text-[var(--color-text-tertiary)]"
                      }`}
                    >
                      {t === "sync" ? "同步" : t === "restore" ? "恢复" : "备份"}
                    </button>
                  ))}
                </div>

                {detailHistTab === "sync" && (
                  <div className="mt-3">
                    {detailSyncHistory === null ? (
                      <p className="py-6 text-center text-[13px] text-[var(--color-text-muted)]">加载中…</p>
                    ) : detailSyncHistory.length === 0 ? (
                      <div className="rounded-md border border-dashed border-[var(--color-border-subtle)] py-6 text-center text-[13px] text-[var(--color-text-muted)]">
                        还没有同步记录。
                      </div>
                    ) : (
                      <div className="space-y-1.5">
                        {detailSyncHistory.map((h, i) => (
                          <div
                            key={`${h.ts}-${i}`}
                            className="flex items-center justify-between gap-3 rounded-md border border-[var(--color-border-subtle)] bg-[var(--color-bg-secondary)] px-3 py-2"
                          >
                            <span className="shrink-0 text-[13px] font-semibold text-[var(--color-text-secondary)]">
                              {h.ts.slice(0, 16)}
                            </span>
                            {h.ok ? (
                              <span className="shrink-0 font-mono text-[12px] text-[var(--color-text-muted)]">
                                <span className="text-[var(--color-accent)]">+{h.added}</span>
                                {" / "}
                                <span className="text-red-500">-{h.deleted}</span>
                              </span>
                            ) : (
                              <span className="min-w-0 truncate text-[12px] text-red-500" title={h.error ?? ""}>
                                失败：{h.error}
                              </span>
                            )}
                          </div>
                        ))}
                      </div>
                    )}
                  </div>
                )}

                {detailHistTab === "restore" && (
                  <div className="mt-3">
                    {detailRestoreHistory === null ? (
                      <p className="py-6 text-center text-[13px] text-[var(--color-text-muted)]">加载中…</p>
                    ) : detailRestoreHistory.length === 0 ? (
                      <div className="rounded-md border border-dashed border-[var(--color-border-subtle)] py-6 text-center text-[13px] text-[var(--color-text-muted)]">
                        还没有恢复记录。点项目卡片上的"恢复"按钮后会记录在这里。
                      </div>
                    ) : (
                      <div className="space-y-1.5">
                        {detailRestoreHistory.map((h, i) => (
                          <div
                            key={`${h.ts}-${i}`}
                            className="flex items-center justify-between gap-3 rounded-md border border-[var(--color-border-subtle)] bg-[var(--color-bg-secondary)] px-3 py-2"
                          >
                            <span className="shrink-0 text-[13px] font-semibold text-[var(--color-text-secondary)]">
                              {h.ts.slice(0, 16)}
                            </span>
                            <span className="min-w-0 truncate text-[12px] text-[var(--color-text-muted)]" title={h.message}>
                              {h.kind === "project_claimed" ? "关联并恢复" : "恢复"} ·{" "}
                              {h.message.replace(/^已恢复项目 [^：]+：|^关联了项目 [^(（]+[（(]/, "")}
                            </span>
                          </div>
                        ))}
                      </div>
                    )}
                  </div>
                )}

                {detailHistTab === "backup" && (
                  <div className="mt-3">
                    {detailVersions === null ? (
                      <p className="py-6 text-center text-[13px] text-[var(--color-text-muted)]">加载中…</p>
                    ) : detailVersions.length === 0 ? (
                      <div className="rounded-md border border-dashed border-[var(--color-border-subtle)] py-6 text-center text-[13px] text-[var(--color-text-muted)]">
                        还没有备份版本。配置远端后每轮同步会自动生成。
                      </div>
                    ) : (
                      <div className="space-y-1.5">
                        {detailVersions.map((v) => (
                          <div
                            key={v.sha}
                            className="flex items-center justify-between gap-3 rounded-md border border-[var(--color-border-subtle)] bg-[var(--color-bg-secondary)] px-3 py-2"
                          >
                            <div className="min-w-0">
                              <div className="truncate text-[13px] font-semibold text-[var(--color-text-secondary)]">
                                {v.time.slice(0, 16)}
                              </div>
                              <div className="truncate text-[12px] text-[var(--color-text-muted)]">{v.message}</div>
                              <div className="truncate text-[11px] text-[var(--color-text-faint)]">
                                {v.author ? `${v.author} · ` : ""}
                                {v.sha}
                              </div>
                            </div>
                            <button
                              onClick={() => restoreFromDetail(v.sha)}
                              className="shrink-0 rounded-lg border border-[var(--color-border-subtle)] px-2 py-1 text-[12px] font-medium text-[var(--color-text-secondary)] hover:bg-[var(--color-surface-hover)]"
                            >
                              恢复此版本
                            </button>
                          </div>
                        ))}
                      </div>
                    )}
                  </div>
                )}
              </>
            )}
            </div>
            <div className="flex justify-end border-t border-[var(--color-border-subtle)] px-6 py-4">
              <button
                onClick={() => setShowDetailOpen(false)}
                className="rounded-lg px-3 py-2 text-sm text-[var(--color-text-secondary)] hover:bg-[var(--color-surface-hover)]"
              >
                关闭
              </button>
            </div>
          </>
        )}
      </div>

      {/* 移除确认 */}
      <ConfirmDialog
        open={!!showRemove}
        title={`移除项目 ${showRemove?.name ?? ""}`}
        message="仅移除注册信息，中央备份仓中的历史快照会保留。"
        confirmLabel="移除"
        onClose={() => setShowRemove(null)}
        onConfirm={async () => {
          await handleRemove();
        }}
      />
    </div>
  );
}
