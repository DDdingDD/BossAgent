const { contextBridge, ipcRenderer } = require('electron');

// 桥接刻意收窄：渲染进程只能读写桌面设置、同步主题、打开 BOSSAGENT_HOME 内的路径、发起应用内 BOSS 登录。
// 运行时令牌留在主进程（webRequest 注入），任何 API 凭据都不经此桥暴露。
contextBridge.exposeInMainWorld('bossagentDesktop', {
  platform: process.platform,
  getSettings: () => ipcRenderer.invoke('bossagent:settings:get'),
  setSettings: (settings) => ipcRenderer.invoke('bossagent:settings:set', settings),
  setTheme: (theme) => {
    if (theme === 'dark' || theme === 'light') {
      ipcRenderer.send('bossagent:theme-changed', theme);
    }
  },
  openPath: (target) => ipcRenderer.invoke('bossagent:open-path', target),
  startBossLogin: (projectId) => ipcRenderer.invoke('bossagent:boss-login:start', projectId),
});

window.addEventListener('DOMContentLoaded', () => {
  document.documentElement.dataset.desktopPlatform = process.platform;
});
