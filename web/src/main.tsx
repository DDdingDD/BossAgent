// 渲染进程入口。打包版 CSP 为 `script-src 'self'`（desktop/main.mjs），因此 index.html 无内联脚本，
// 首帧主题在这里按上次缓存的模式应用，设置加载后由 useSettings 对齐。

import React from 'react';
import ReactDOM from 'react-dom/client';
import './i18n';
import './styles/index.css';
import { App } from './App';
import { applyTheme, normalizeThemeMode } from './theme';

applyTheme(normalizeThemeMode(localStorage.getItem('bossagent.theme')));

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
