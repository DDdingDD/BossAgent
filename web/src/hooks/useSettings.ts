// 设置（ARCH 附录 F）：`GET/PUT /api/settings`。主题与语言在加载 / 变更后立即应用到 <html> 与 i18next。

import { useCallback, useEffect, useState } from 'react';
import { api, errorMessage } from '../api';
import { changeLocale, normalizeLocale } from '../i18n';
import { applyTheme, normalizeThemeMode, useSystemThemeChange } from '../theme';
import type { AppSettings, ThemeMode } from '../types';

export function useSettings() {
  const [settings, setSettings] = useState<AppSettings | null>(null);
  const [error, setError] = useState<string | null>(null);

  const reload = useCallback(async () => {
    try {
      setSettings(await api.settings.get());
      setError(null);
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload]);

  const theme = normalizeThemeMode(settings?.['ui.theme']);
  useEffect(() => {
    // 缓存给下次首帧（main.tsx），避免深色模式下闪白
    localStorage.setItem('bossagent.theme', theme);
    applyTheme(theme);
  }, [theme]);
  useSystemThemeChange(theme, () => applyTheme(theme));

  const locale = normalizeLocale(settings?.['ui.locale']);
  useEffect(() => {
    void changeLocale(locale);
  }, [locale]);

  const update = useCallback(
    async (patch: Partial<AppSettings> & Record<string, unknown>) => {
      try {
        const next = await api.settings.update(patch);
        setSettings(next);
        setError(null);
        return true;
      } catch (e) {
        setError(errorMessage(e));
        return false;
      }
    },
    [],
  );

  const setTheme = useCallback((mode: ThemeMode) => update({ 'ui.theme': mode }), [update]);

  return { settings, theme, locale, error, reload, update, setTheme };
}
