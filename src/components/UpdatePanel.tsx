import { useCallback, useEffect, useRef, useState } from "react";
import { RefreshCw, Download, ExternalLink, RotateCcw } from "lucide-react";
import { toast } from "sonner";
import { ConfirmDialog } from "./ConfirmDialog";
import { appRestart } from "../lib/tauri";
import {
  checkForUpdate,
  getIgnoredVersion,
  setIgnoredVersion as persistIgnoredVersion,
  openReleasesPage,
  type UpdateCheckResult,
} from "../lib/updater";

type Phase =
  | "idle"
  | "checking"
  | "latest"
  | "available"
  | "downloading"
  | "installing"
  | "installed"
  | "error";

const btn =
  "inline-flex h-7 items-center gap-1.5 rounded-lg border border-[var(--color-border-subtle)] px-2.5 text-[13px] text-[var(--color-text-secondary)] hover:bg-[var(--color-surface-hover)] disabled:opacity-50 disabled:cursor-not-allowed";

/**
 * 「关于」卡片内的更新区块：版本行 + 检查更新按钮 + 全部状态内联展示
 * （已最新 / 发现新版本 / 下载安装 / 待重启 / 失败兜底），无独立卡片与弹窗。
 */
export function UpdatePanel() {
  const [appVersion, setAppVersion] = useState("");
  const [phase, setPhase] = useState<Phase>("idle");
  const [result, setResult] = useState<UpdateCheckResult | null>(null);
  const [ignoredVersion, setIgnoredVersion] = useState<string | null>(null);
  const [received, setReceived] = useState(0);
  const [total, setTotal] = useState<number | null>(null);
  const [errorMsg, setErrorMsg] = useState("");
  const [confirmRestart, setConfirmRestart] = useState(false);
  const latestTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    checkForUpdate()
      .then((r) => setAppVersion(r.currentVersion))
      .catch(() => setAppVersion("—"));
    getIgnoredVersion().then(setIgnoredVersion);
    return () => {
      if (latestTimer.current) clearTimeout(latestTimer.current);
    };
  }, []);

  const runCheck = useCallback(async () => {
    setPhase("checking");
    setErrorMsg("");
    try {
      const r = await checkForUpdate();
      setResult(r);
      setIgnoredVersion(await getIgnoredVersion());
      if (r.update) {
        setPhase("available");
      } else {
        setPhase("latest");
        // 「已是最新版本」数秒后自动收起；期间发起新检查则不打断
        if (latestTimer.current) clearTimeout(latestTimer.current);
        latestTimer.current = setTimeout(() => {
          setPhase((p) => (p === "latest" ? "idle" : p));
        }, 4000);
      }
    } catch (e) {
      setErrorMsg(String(e));
      setPhase("error");
    }
  }, []);

  const startUpdate = useCallback(async () => {
    const update = result?.update;
    if (!update) return;
    setPhase("downloading");
    setReceived(0);
    setTotal(null);
    try {
      await update.downloadAndInstall((event) => {
        if (event.event === "Started") {
          setTotal(event.data.contentLength ?? null);
        } else if (event.event === "Progress") {
          setReceived((r) => r + event.data.chunkLength);
        } else if (event.event === "Finished") {
          setPhase("installing");
        }
      });
      setPhase("installed");
    } catch (e) {
      setErrorMsg(String(e));
      setPhase("error");
    }
  }, [result]);

  const ignore = useCallback(async () => {
    const version = result?.update?.version;
    if (!version) return;
    try {
      await persistIgnoredVersion(version);
      setIgnoredVersion(version);
      toast.success(`已忽略 v${version}，出现更高版本时会重新提示`);
    } catch (e) {
      toast.error(`忽略失败：${e}`);
    }
  }, [result]);

  const unignore = useCallback(async () => {
    try {
      await persistIgnoredVersion(null);
      setIgnoredVersion(null);
    } catch (e) {
      toast.error(`取消忽略失败：${e}`);
    }
  }, []);

  const busy = phase === "checking" || phase === "downloading" || phase === "installing";
  const update = result?.update ?? null;
  const percent = total !== null && total > 0 ? Math.round((received / total) * 100) : null;

  return (
    <>
      {/* 版本行：行尾「检查更新」按钮 */}
      <div className="flex items-center justify-between gap-3 px-4 py-3 text-[13px]">
        <span className="text-[var(--color-text-secondary)]">版本</span>
        <div className="flex shrink-0 items-center gap-2">
          <span className="font-mono text-[12px] text-[var(--color-text-muted)]">
            {appVersion || "—"}
          </span>
          <button onClick={runCheck} disabled={busy} className={btn} title="检查更新">
            <RefreshCw size={13} className={phase === "checking" ? "animate-spin" : ""} />
            {phase === "checking" ? "检查中…" : "检查更新"}
          </button>
        </div>
      </div>

      {/* 状态区：全部内联在版本行下方 */}
      {phase === "latest" ? (
        <div className="border-t border-[var(--color-border-faint)] px-4 py-2.5 text-[12px] text-[var(--color-accent)]">
          已是最新版本
        </div>
      ) : null}

      {phase === "available" && update ? (
        <div className="border-t border-[var(--color-border-faint)] px-4 py-3">
          <div className="flex items-center gap-2">
            <span className="text-[13px] font-medium text-[var(--color-text-primary)]">
              发现新版本 v{update.version}
            </span>
            {ignoredVersion === update.version ? (
              <span className="rounded-full border border-[var(--color-border-subtle)] px-2 py-0.5 text-[11px] text-[var(--color-text-muted)]">
                已忽略此版本
              </span>
            ) : null}
          </div>
          {update.body ? (
            <p className="mt-1.5 whitespace-pre-wrap text-[12px] leading-[18px] text-[var(--color-text-secondary)]">
              {update.body}
            </p>
          ) : null}
          <div className="mt-2.5 flex items-center gap-2">
            {ignoredVersion === update.version ? (
              <button onClick={unignore} className={btn}>
                <RotateCcw size={13} /> 取消忽略
              </button>
            ) : (
              <button
                onClick={startUpdate}
                className="inline-flex h-7 items-center gap-1.5 rounded-lg bg-[var(--color-accent-dark)] px-3 text-[13px] font-medium text-white hover:bg-[var(--color-accent)] disabled:opacity-50"
              >
                <Download size={13} /> 立即更新
              </button>
            )}
            <button onClick={openReleasesPage} className={btn}>
              <ExternalLink size={13} /> 查看发布页
            </button>
            {ignoredVersion !== update.version ? (
              <button onClick={ignore} className={btn}>忽略此版本</button>
            ) : null}
          </div>
        </div>
      ) : null}

      {phase === "downloading" || phase === "installing" ? (
        <div className="border-t border-[var(--color-border-faint)] px-4 py-3">
          <div className="flex items-center justify-between text-[12px] text-[var(--color-text-secondary)]">
            <span>
              {phase === "installing"
                ? "正在安装更新…"
                : percent !== null
                  ? `正在下载更新… ${percent}%`
                  : `正在下载更新… ${(received / 1024 / 1024).toFixed(1)} MB`}
            </span>
            {percent !== null ? (
              <span className="font-mono text-[11px] text-[var(--color-text-muted)]">
                {(received / 1024 / 1024).toFixed(1)} / {(total! / 1024 / 1024).toFixed(1)} MB
              </span>
            ) : null}
          </div>
          <div className="mt-1.5 h-1.5 overflow-hidden rounded-full bg-[var(--color-surface-hover)]">
            <div
              className="h-full rounded-full bg-[var(--color-accent)] transition-[width]"
              style={{ width: `${percent ?? 0}%` }}
            />
          </div>
        </div>
      ) : null}

      {phase === "installed" ? (
        <div className="flex items-center justify-between gap-3 border-t border-[var(--color-border-faint)] bg-[var(--color-accent-bg)] px-4 py-2.5">
          <span className="text-[13px] text-[var(--color-text-primary)]">
            更新安装完成，重启后生效
          </span>
          <button
            onClick={() => setConfirmRestart(true)}
            className="inline-flex h-7 shrink-0 items-center gap-1.5 rounded-lg bg-[var(--color-accent-dark)] px-3 text-[13px] font-medium text-white hover:bg-[var(--color-accent)]"
          >
            <RotateCcw size={13} /> 立即重启
          </button>
        </div>
      ) : null}

      {phase === "error" ? (
        <div className="border-t border-[var(--color-border-faint)] px-4 py-3">
          <p className="text-[12px] leading-[18px] text-[var(--color-danger)]">
            检查或安装更新失败：{errorMsg}
          </p>
          <div className="mt-2 flex items-center gap-2">
            <button onClick={runCheck} disabled={busy} className={btn}>重试</button>
            <button onClick={openReleasesPage} className={btn}>
              <ExternalLink size={13} /> 打开发布页手动下载
            </button>
          </div>
        </div>
      ) : null}

      {/* 重启为二次确认 */}
      <ConfirmDialog
        open={confirmRestart}
        title="重启应用"
        tone="warning"
        confirmLabel="立即重启"
        message={`应用将以新版本重启，未完成的同步任务会在重启后继续。`}
        onClose={() => setConfirmRestart(false)}
        onConfirm={async () => {
          try {
            await appRestart();
          } catch (e) {
            toast.error(`重启失败：${e}`);
          }
        }}
      />
    </>
  );
}
