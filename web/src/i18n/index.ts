// i18next 初始化：语言真源是后端设置 `ui.locale`（附录 F），不用浏览器语言探测。
// Vite 对 JSON 支持热更新，这里不再手写 HMR 逻辑。

import i18n from 'i18next';
import { initReactI18next } from 'react-i18next';

import en from './locales/en.json';
import zhCN from './locales/zh-CN.json';

export const LOCALES = ['zh-CN', 'en'] as const;
export type Locale = (typeof LOCALES)[number];
export const DEFAULT_LOCALE: Locale = 'zh-CN';

void i18n.use(initReactI18next).init({
  resources: {
    'zh-CN': { translation: zhCN },
    en: { translation: en },
  },
  lng: DEFAULT_LOCALE,
  fallbackLng: DEFAULT_LOCALE,
  interpolation: { escapeValue: false },
});

export function normalizeLocale(value: unknown): Locale {
  return LOCALES.includes(value as Locale) ? (value as Locale) : DEFAULT_LOCALE;
}

export function changeLocale(value: unknown): Promise<unknown> {
  const next = normalizeLocale(value);
  document.documentElement.lang = next;
  return i18n.language === next ? Promise.resolve() : i18n.changeLanguage(next);
}

export default i18n;
