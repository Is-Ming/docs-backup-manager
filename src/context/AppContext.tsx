/* eslint-disable react-refresh/only-export-components */
import {
  createContext,
  useContext,
  useState,
  useCallback,
  useEffect,
  type ReactNode,
} from "react";
import { checkForUpdate } from "../lib/updater";

/** 被动检查节奏：启动 30 秒后一次，此后每 24 小时一次。 */
const PASSIVE_CHECK_DELAY_MS = 30_000;
const PASSIVE_CHECK_INTERVAL_MS = 24 * 60 * 60 * 1000;

interface AppState {
  /** 全局错误（数据加载失败等），Layout 顶部横幅展示。 */
  appError: string | null;
  /** 手动刷新（Ctrl+R）：重载窗口，让各视图重新拉取数据。 */
  refreshAppData: () => Promise<void>;
  clearAppError: () => void;
  /** 被动检查发现的未忽略新版本号；非空时侧边栏「设置」项显示徽标。 */
  updateAvailable: string | null;
  /** 进入设置页后清除徽标。 */
  clearUpdateBadge: () => void;
}

const AppContext = createContext<AppState | null>(null);

export function AppProvider({ children }: { children: ReactNode }) {
  const [appError, setAppError] = useState<string | null>(null);
  const [updateAvailable, setUpdateAvailable] = useState<string | null>(null);

  const refreshAppData = useCallback(async () => {
    window.location.reload();
  }, []);

  const clearUpdateBadge = useCallback(() => setUpdateAvailable(null), []);

  // 被动检查：失败静默（仅记录），下一周期重试；不弹窗，只点亮徽标。
  const passiveCheck = useCallback(async () => {
    try {
      const r = await checkForUpdate();
      if (r.update && !r.ignored) {
        setUpdateAvailable(r.update.version);
      }
    } catch (e) {
      console.warn("[updater] passive check failed:", e);
    }
  }, []);

  useEffect(() => {
    const timer = setTimeout(passiveCheck, PASSIVE_CHECK_DELAY_MS);
    const interval = setInterval(passiveCheck, PASSIVE_CHECK_INTERVAL_MS);
    return () => {
      clearTimeout(timer);
      clearInterval(interval);
    };
  }, [passiveCheck]);

  return (
    <AppContext.Provider
      value={{
        appError,
        refreshAppData,
        clearAppError: () => setAppError(null),
        updateAvailable,
        clearUpdateBadge,
      }}
    >
      {children}
    </AppContext.Provider>
  );
}

export function useApp() {
  const ctx = useContext(AppContext);
  if (!ctx) throw new Error("useApp must be used within AppProvider");
  return ctx;
}
