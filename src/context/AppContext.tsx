/* eslint-disable react-refresh/only-export-components */
import { createContext, useContext, useState, useCallback, type ReactNode } from "react";

interface AppState {
  /** 全局错误（数据加载失败等），Layout 顶部横幅展示。 */
  appError: string | null;
  /** 手动刷新（Ctrl+R）：重载窗口，让各视图重新拉取数据。 */
  refreshAppData: () => Promise<void>;
  clearAppError: () => void;
}

const AppContext = createContext<AppState | null>(null);

export function AppProvider({ children }: { children: ReactNode }) {
  const [appError, setAppError] = useState<string | null>(null);

  const refreshAppData = useCallback(async () => {
    window.location.reload();
  }, []);

  return (
    <AppContext.Provider
      value={{
        appError,
        refreshAppData,
        clearAppError: () => setAppError(null),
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
