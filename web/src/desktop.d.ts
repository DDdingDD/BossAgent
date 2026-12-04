import type { DesktopSettings, TaskView } from './types';

declare global {
  interface Window {
    /** Electron preload 暴露的窄桥接（desktop/preload.cjs）；浏览器直开时为 undefined。不含运行时令牌。 */
    bossagentDesktop?: {
      platform: string;
      getSettings: () => Promise<DesktopSettings>;
      setSettings: (settings: Omit<DesktopSettings, 'supported'>) => Promise<DesktopSettings>;
      setTheme: (theme: 'dark' | 'light') => void;
      openPath: (target: string) => Promise<void>;
      startBossLogin: (projectId: number) => Promise<TaskView>;
    };
  }
}

export {};
