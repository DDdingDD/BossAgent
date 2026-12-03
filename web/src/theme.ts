// 主题（ARCH 附录 F `ui.theme`）：真源是后端设置；这里只负责把模式应用到 <html> 并同步 Electron 标题栏覆盖色。
// 首次渲染前（main.tsx）先按本地默认应用一次，设置加载后再对齐。

import { useEffect } from 'react';
import type { ThemeMode } from './types';

export type ResolvedTheme = 'dark' | 'light';

export function normalizeThemeMode(value: unknown): ThemeMode {
  return value === 'dark' || value === 'light' ? value : 'system';
}

export function resolveTheme(mode: ThemeMode): ResolvedTheme {
  return mode === 'system' ? (window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light') : mode;
}

export function applyTheme(mode: ThemeMode): ResolvedTheme {
  const resolved = resolveTheme(mode);
  const root = document.documentElement;
  root.dataset.themeMode = mode;
  root.classList.toggle('dark', resolved === 'dark');
  root.style.colorScheme = resolved;
  window.bossagentDesktop?.setTheme(resolved);
  return resolved;
}

/** 系统主题变化时（仅 `system` 模式需要）重新应用。 */
export function useSystemThemeChange(mode: ThemeMode, onChange: () => void) {
  useEffect(() => {
    if (mode !== 'system') return undefined;
    const media = window.matchMedia('(prefers-color-scheme: dark)');
    media.addEventListener('change', onChange);
    return () => media.removeEventListener('change', onChange);
  }, [mode, onChange]);
}

export function isDesktop(): boolean {
  return typeof window !== 'undefined' && window.bossagentDesktop !== undefined;
}
