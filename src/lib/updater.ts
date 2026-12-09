import { check, type Update } from "@tauri-apps/plugin-updater";
import { getVersion } from "@tauri-apps/api/app";
import { openUrl } from "@tauri-apps/plugin-opener";
import { getSettings, setSettings } from "./tauri";

/** GitHub Releases 页（更新失败时的手动下载兜底出口）。 */
export const RELEASES_URL =
  "https://github.com/Is-Ming/docs-backup-manager/releases/latest";

/** 忽略版本的 KV 设置键（单值覆盖：新值即更高版本，天然恢复提示）。 */
const IGNORED_VERSION_KEY = "updater.ignored_version";

export async function getIgnoredVersion(): Promise<string | null> {
  try {
    const v = await getSettings(IGNORED_VERSION_KEY);
    return v && v.trim() ? v.trim() : null;
  } catch {
    return null;
  }
}

export async function setIgnoredVersion(version: string | null): Promise<void> {
  await setSettings(IGNORED_VERSION_KEY, version ?? "");
}

export interface UpdateCheckResult {
  currentVersion: string;
  /** 仅当元数据版本高于当前版本时非空（插件内部已做版本比对）。 */
  update: Update | null;
  /** 发现的新版本是否被用户忽略。 */
  ignored: boolean;
}

/**
 * 检查更新：拉取 latest.json、与当前版本比对并附带忽略标记。
 * 网络等失败直接抛出，由调用方决定展示或静默。
 */
export async function checkForUpdate(): Promise<UpdateCheckResult> {
  const [update, currentVersion, ignoredVersion] = await Promise.all([
    check(),
    getVersion(),
    getIgnoredVersion(),
  ]);
  return {
    currentVersion,
    update,
    ignored: update !== null && update.version === ignoredVersion,
  };
}

export const openReleasesPage = () => openUrl(RELEASES_URL);
