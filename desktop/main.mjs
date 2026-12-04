// BossAgent Electron 主进程（ARCH §5.3、§7.1、§8.6、§11.2、ADR-009）。
//
// 启动：单实例锁 → 运行时令牌 randomBytes(32)（只存在于本进程）→ 选空闲端口 → 以 env 契约 spawn Rust
// （backend/src/config.rs）→ 健康轮询 250 ms × 80 → webRequest 注入 X-BossAgent-Token（REST 与 ws:// 升级）
// 与 CSP → 加载渲染进程（打包版由 Rust 同源托管；dev 为 Vite）→ 托盘。
// 渲染进程永远拿不到令牌：不经 preload / IPC 暴露，不进 URL。

import { app, BrowserWindow, dialog, ipcMain, Menu, nativeTheme, session, shell, Tray } from 'electron';
import { randomBytes } from 'node:crypto';
import { spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { mkdir, readdir, readFile, writeFile } from 'node:fs/promises';
import { createServer } from 'node:net';
import { dirname, isAbsolute, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createBossLogin } from './boss-login.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const isPackaged = app.isPackaged;
const TOKEN_HEADER = 'X-BossAgent-Token';
const HEALTH_INTERVAL_MS = 250;
const HEALTH_ATTEMPTS = 80; // 250 ms × 80 = 20 s
const STOP_TIMEOUT_MS = 2500; // POST /api/system/shutdown
const BACKEND_EXIT_GRACE_MS = 8000; // Rust 停 Pi ≤ 5 s + sidecar ≤ 3 s，之后 taskkill 兜底

const hasSingleInstanceLock = app.requestSingleInstanceLock();
if (!hasSingleInstanceLock) app.quit();

let mainWindow;
let tray;
let backend = null;
let backendUrl = '';
let rendererUrl = '';
let runtimeToken = '';
let bossagentHome = '';
let layout = null;
let backendError = '';
let isQuitting = false;
let bossLogin = null;
let desktopSettings = normalizeSettings();

function normalizeSettings(value = {}) {
  return {
    openAtLogin: value.openAtLogin === true,
    startMinimized: value.startMinimized === true,
    keepRunningInTray: value.keepRunningInTray === true,
  };
}

function settingsPath() {
  return join(app.getPath('userData'), 'desktop-settings.json');
}

async function loadSettings() {
  try {
    desktopSettings = normalizeSettings(JSON.parse(await readFile(settingsPath(), 'utf8')));
  } catch {
    desktopSettings = normalizeSettings();
  }
  applyLoginItemSettings();
}

async function saveSettings() {
  await mkdir(dirname(settingsPath()), { recursive: true });
  await writeFile(settingsPath(), `${JSON.stringify(desktopSettings, null, 2)}\n`, 'utf8');
}

function applyLoginItemSettings() {
  if (!isPackaged) return;
  app.setLoginItemSettings({ open: desktopSettings.openAtLogin, path: process.execPath, args: ['--hidden'] });
}

const sleep = (ms) => new Promise((resolveSleep) => setTimeout(resolveSleep, ms));

// 打包版：resources/{backend,resources,web}；dev：仓库布局，Electron 同样 spawn Rust（带 BOSSAGENT_DEV=1）。
function resolveLayout() {
  if (isPackaged) {
    const resources = process.resourcesPath;
    const bin = join(resources, 'backend', 'bossagent-backend.exe');
    if (!existsSync(bin) || !existsSync(join(resources, 'web', 'index.html'))) {
      throw new Error('桌面应用资源不完整（缺少后端程序或前端文件）。请重新安装 BossAgent。');
    }
    return { bin, resourceDir: join(resources, 'resources'), webDir: join(resources, 'web'), dev: null };
  }
  const root = resolve(here, '..');
  const bin = process.env.BOSSAGENT_BACKEND_BIN || join(root, 'backend', 'target', 'debug', 'bossagent-backend.exe');
  if (!existsSync(bin)) {
    throw new Error(`未找到后端程序 ${bin}。请先运行 npm run build:backend（或 cargo build）。`);
  }
  return {
    bin,
    resourceDir: join(root, 'resources'),
    webDir: null,
    dev: { vitePort: Number(process.env.BOSSAGENT_VITE_PORT) || 5173, port: Number(process.env.BOSSAGENT_BACKEND_PORT) || 0 },
  };
}

// 继承当前 env 但剔除所有 BOSSAGENT_*（避免开发 shell 里的残留值覆盖本次契约），再写入本次值。
function backendEnv(port) {
  const env = {};
  for (const [key, value] of Object.entries(process.env)) {
    if (!key.toUpperCase().startsWith('BOSSAGENT_') && value !== undefined) env[key] = value;
  }
  Object.assign(env, {
    BOSSAGENT_HOME: bossagentHome,
    BOSSAGENT_PORT: String(port),
    BOSSAGENT_RUNTIME_TOKEN: runtimeToken,
    BOSSAGENT_RESOURCE_DIR: layout.resourceDir,
  });
  if (layout.webDir) env.BOSSAGENT_WEB_DIR = layout.webDir;
  if (layout.dev) {
    env.BOSSAGENT_DEV = '1';
    env.BOSSAGENT_VITE_PORT = String(layout.dev.vitePort);
  }
  return env;
}

function findFreePort() {
  return new Promise((resolvePort, reject) => {
    const server = createServer();
    server.unref();
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const address = server.address();
      const port = typeof address === 'object' && address ? address.port : undefined;
      server.close((error) => (error ? reject(error) : resolvePort(port)));
    });
  });
}

async function startBackend() {
  layout = resolveLayout();
  bossagentHome = process.env.BOSSAGENT_HOME || join(app.getPath('documents'), 'BossAgent');
  await mkdir(bossagentHome, { recursive: true });
  runtimeToken = randomBytes(32).toString('base64url');
  const port = layout.dev?.port || (await findFreePort());
  backendUrl = `http://127.0.0.1:${port}`;
  rendererUrl = isPackaged ? backendUrl : `http://localhost:${layout.dev.vitePort}`;
  backend = spawn(layout.bin, [], {
    cwd: bossagentHome,
    windowsHide: true,
    env: backendEnv(port),
    stdio: ['ignore', 'inherit', 'inherit'],
  });
  backend.once('error', (error) => {
    backendError = error.message;
    if (!isQuitting) dialog.showErrorBox('BossAgent 后端无法启动', error.message);
  });
  backend.once('exit', (code) => {
    if (isQuitting) return;
    dialog.showErrorBox('BossAgent 后端已退出', `后端进程意外退出（代码 ${code ?? 'unknown'}）。\n请查看 ${join(bossagentHome, 'logs')} 下的日志后重新打开应用。`);
    app.quit();
  });
  await waitForBackend();
}

async function waitForBackend() {
  const log = join(bossagentHome, 'logs');
  for (let attempt = 0; attempt < HEALTH_ATTEMPTS; attempt += 1) {
    if (backendError) throw new Error(`BossAgent 后端无法启动：${backendError}`);
    if (backend.exitCode !== null) throw new Error(`BossAgent 后端启动失败（退出码 ${backend.exitCode}）。请查看 ${log} 下的日志`);
    try {
      const response = await fetch(`${backendUrl}/api/health`, { headers: { [TOKEN_HEADER]: runtimeToken }, signal: AbortSignal.timeout(2000) });
      if (response.ok) return;
    } catch {
      // 后端还在启动（迁移、环境检测、拉起 Pi）
    }
    await sleep(HEALTH_INTERVAL_MS);
  }
  throw new Error('BossAgent 后端启动超时（20 秒）。请查看日志后重试。');
}

// 令牌注入（ADR-009）：只对后端源与 dev 代理路径生效，绝不给第三方请求加头。
// 打包版渲染进程与后端同源：`${backendUrl}/*` 同时覆盖页面、静态资源、REST 与 ws:// 升级。
function attachRuntimeTokenInjection() {
  const backendPort = new URL(backendUrl).port;
  const urls = [`${backendUrl}/*`, `ws://127.0.0.1:${backendPort}/*`];
  if (!isPackaged) {
    // dev：渲染进程经 Vite 代理访问 /api 与 /ws（HMR 的 ws://localhost:<vite>/ 不在范围内）
    const vite = new URL(rendererUrl);
    urls.push(`${rendererUrl}/api/*`, `ws://${vite.host}/ws/*`);
  }
  session.defaultSession.webRequest.onBeforeSendHeaders({ urls }, (details, callback) => {
    callback({ requestHeaders: { ...details.requestHeaders, [TOKEN_HEADER]: runtimeToken } });
  });
}

// CSP：打包版严格同源；dev 放宽（Vite HMR 需要内联脚本与到 dev server 的 ws 连接）。
function attachContentSecurityPolicy() {
  const csp = isPackaged
    ? "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self' ws://127.0.0.1:*; object-src 'none'; base-uri 'self'; frame-ancestors 'none'"
    : "default-src 'self' 'unsafe-inline' 'unsafe-eval' data: blob: ws://localhost:* ws://127.0.0.1:* http://127.0.0.1:* http://localhost:*; object-src 'none'; base-uri 'self'; frame-ancestors 'none'";
  const urls = isPackaged ? [`${backendUrl}/*`] : [`${rendererUrl}/*`];
  session.defaultSession.webRequest.onHeadersReceived({ urls }, (details, callback) => {
    const isHtml = Object.entries(details.responseHeaders || {}).some(([k, v]) => k.toLowerCase() === 'content-type' && String(v).includes('text/html'));
    if (isHtml) details.responseHeaders['Content-Security-Policy'] = [csp];
    callback({ responseHeaders: details.responseHeaders });
  });
}

function trustedUrl(url) {
  try {
    return new URL(url).origin === new URL(rendererUrl).origin;
  } catch {
    return false;
  }
}

const desktopTheme = {
  dark: {
    backgroundColor: '#0b0f14',
    titleBarOverlay: { color: '#11161d', symbolColor: '#e6edf3', height: 40 },
  },
  light: {
    backgroundColor: '#f6f8fa',
    titleBarOverlay: { color: '#ffffff', symbolColor: '#1f2328', height: 40 },
  },
};

function applyDesktopTheme(theme) {
  if (!mainWindow || mainWindow.isDestroyed()) return;
  const palette = desktopTheme[theme] || desktopTheme.light;
  mainWindow.setBackgroundColor(palette.backgroundColor);
  if (process.platform !== 'darwin') mainWindow.setTitleBarOverlay(palette.titleBarOverlay);
}

function showMainWindow() {
  if (!mainWindow || mainWindow.isDestroyed()) return;
  if (mainWindow.isMinimized()) mainWindow.restore();
  mainWindow.show();
  mainWindow.focus();
}

async function syncTray() {
  if (!desktopSettings.keepRunningInTray) {
    tray?.destroy();
    tray = undefined;
    return;
  }
  if (tray) return;
  const icon = await app.getFileIcon(process.execPath, { size: 'small' });
  tray = new Tray(icon);
  tray.setToolTip('BossAgent');
  tray.setContextMenu(Menu.buildFromTemplate([
    { label: '打开 BossAgent', click: showMainWindow },
    { type: 'separator' },
    { label: '退出 BossAgent', click: () => app.quit() },
  ]));
  tray.on('click', showMainWindow);
}

async function createWindow() {
  const initial = nativeTheme.shouldUseDarkColors ? 'dark' : 'light';
  mainWindow = new BrowserWindow({
    width: 1440,
    height: 960,
    minWidth: 1120,
    minHeight: 720,
    show: false,
    titleBarStyle: process.platform === 'darwin' ? 'hiddenInset' : 'hidden',
    ...(process.platform !== 'darwin' ? { titleBarOverlay: desktopTheme[initial].titleBarOverlay } : {}),
    backgroundColor: desktopTheme[initial].backgroundColor,
    webPreferences: {
      preload: join(here, 'preload.cjs'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      webSecurity: true,
    },
  });
  mainWindow.setMenuBarVisibility(false);
  mainWindow.on('close', (event) => {
    if (!isQuitting && desktopSettings.keepRunningInTray) {
      event.preventDefault();
      mainWindow.hide();
    }
  });
  mainWindow.webContents.setWindowOpenHandler(({ url }) => {
    if (url.startsWith('https://')) shell.openExternal(url);
    return { action: 'deny' };
  });
  mainWindow.webContents.on('will-navigate', (event, url) => {
    if (!trustedUrl(url)) event.preventDefault();
  });
  await mainWindow.loadURL(rendererUrl);
  const hiddenLaunch = process.argv.includes('--hidden') && desktopSettings.openAtLogin && desktopSettings.startMinimized && desktopSettings.keepRunningInTray;
  if (!hiddenLaunch) mainWindow.show();
  void devVerify();
}

// 验证钩子（ARCH §14.1 验证项 #1，仅当设置 BOSSAGENT_DEV_VERIFY=1|flow 时生效；dev 与打包版均可）：
// 渲染进程全局对象 / 存储 / 源码中不得出现运行时令牌字面量；REST 与 ws:// 升级请求带令牌由 Rust 日志记录。
// flow 模式额外走一遍"无模型 → 配置 provider → 选模型 → 对话"链路（需要本机 Pi）。
// 报告写到 <HOME>/logs/dev-verify.json，截图 dev-verify*.png；BOSSAGENT_DEV_VERIFY_QUIT=1 时写完即退出应用。
async function devVerify() {
  if (!process.env.BOSSAGENT_DEV_VERIFY || !mainWindow) return;
  const logDir = join(bossagentHome, 'logs');
  const report = { at: new Date().toISOString(), renderer_url: rendererUrl, checks: {}, errors: [] };
  const api = async (method, path, body) => {
    const response = await fetch(`${backendUrl}${path}`, {
      method,
      headers: { [TOKEN_HEADER]: runtimeToken, 'Content-Type': 'application/json' },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(15_000),
    });
    const text = await response.text();
    let parsed = null;
    try { parsed = JSON.parse(text); } catch {}
    return { status: response.status, body: parsed ?? text };
  };
  try {
    await sleep(6000); // 等首屏渲染与 WS 连接
    const contents = mainWindow.webContents;
    const strings = await contents.executeJavaScript(`(() => {
      const out = new Set();
      const seen = new Set();
      const walk = (value, depth) => {
        if (value === null || value === undefined || depth > 2) return;
        if (typeof value === 'string') { if (value.length <= 512) out.add(value); return; }
        if (typeof value !== 'object' && typeof value !== 'function') return;
        if (seen.has(value) || value instanceof Node) return;
        seen.add(value);
        let keys;
        try { keys = Object.keys(value); } catch { return; }
        for (const key of keys.slice(0, 200)) {
          out.add(key);
          try { walk(value[key], depth + 1); } catch {}
        }
      };
      try { walk(window, 0); } catch {}
      for (const storage of [localStorage, sessionStorage]) {
        for (let i = 0; i < storage.length; i += 1) { const k = storage.key(i); out.add(k); out.add(storage.getItem(k)); }
      }
      out.add(document.cookie); out.add(location.href);
      return [...out];
    })()`);
    report.checks.renderer_globals = { strings: strings.length, token_found: strings.some((s) => s.includes(runtimeToken)) };

    // 打包版页面与静态资源也在令牌层之下：源码抓取由主进程带头进行（dev 下 Vite 不校验，头无害）
    const root = new URL(rendererUrl).origin;
    const fetchSource = (url) => fetch(url, { headers: { [TOKEN_HEADER]: runtimeToken } }).then((r) => r.text());
    const html = await fetchSource(rendererUrl);
    const sources = [html];
    for (const match of html.matchAll(/(?:src|href)="([^"]+)"/g)) {
      const url = new URL(match[1], rendererUrl);
      if (url.origin === root) sources.push(await fetchSource(url));
    }
    report.checks.renderer_source = { files: sources.length, token_found: sources.some((s) => s.includes(runtimeToken)) };

    await mkdir(logDir, { recursive: true });
    await writeFile(join(logDir, 'dev-verify.png'), (await contents.capturePage()).toPNG());
    report.screenshot = join(logDir, 'dev-verify.png');
    report.renderer_title = contents.getTitle();

    if (process.env.BOSSAGENT_DEV_VERIFY === 'flow') {
      report.flow = {};
      const stable = async () => {
        let current = null;
        for (let i = 0; i < 60; i += 1) {
          current = await api('GET', '/api/agent/state');
          const status = current.body?.data?.status;
          if (status && !['idle', 'spawning', 'switching', 'stopping'].includes(status)) break;
          await sleep(500);
        }
        return current;
      };
      report.flow.state_before = await api('GET', '/api/agent/state');
      if ((report.flow.state_before.body?.data?.status ?? 'idle') === 'idle') {
        report.flow.create_project = await api('POST', '/api/projects', { name: '验证方向' });
      }
      // 等 Pi 拉起到稳定态（Spawning → NoModel / Ready / Crashed）
      report.flow.state_after = await stable();
      report.flow.prompt_without_model = await api('POST', '/api/agent/prompt', { message: '你好' });
      report.flow.models = await api('GET', '/api/agent/models');
      report.flow.providers = await api('GET', '/api/agent/providers');
      report.flow.sessions = await api('GET', '/api/sessions');
      report.flow.health = await api('GET', '/api/health');
      report.flow.env = await api('GET', '/api/env');
      report.flow.projects = await api('GET', '/api/projects');
      await sleep(1500);
      await writeFile(join(logDir, 'dev-verify-flow.png'), (await contents.capturePage()).toPNG());
      report.flow.screenshot = join(logDir, 'dev-verify-flow.png');

      // 模型配置链路（验证项 #10 / #12）：自定义 provider + 假 Key + 不可达 Base URL → models.json → Pi 重启 → 选模型 → Ready
      const dummyKey = `verify-key-${randomBytes(8).toString('hex')}`;
      report.flow.upsert_provider = await api('PUT', '/api/agent/providers/verify-dummy', {
        api_key: dummyKey,
        base_url: 'http://127.0.0.1:9/v1',
        api: 'openai-completions',
        models: [{ id: 'dummy-model', name: 'Dummy' }],
      });
      report.flow.state_after_provider = await stable();
      report.flow.models_after_provider = await api('GET', '/api/agent/models');
      report.flow.providers_after_provider = await api('GET', '/api/agent/providers');
      report.flow.set_model = await api('PUT', '/api/agent/model', { provider: 'verify-dummy', model_id: 'dummy-model' });
      report.flow.state_after_model = await stable();
      report.flow.prompt_with_model = await api('POST', '/api/agent/prompt', { message: '你好，请介绍一下你自己' });
      // 假 Base URL → Pi 会以错误结束本轮；等它回到 Ready 再取消息
      for (let i = 0; i < 40; i += 1) {
        await sleep(500);
        const s = await api('GET', '/api/agent/state');
        if (s.body?.data?.status === 'ready' && !s.body?.data?.is_streaming) break;
      }
      await sleep(1000);
      report.flow.messages_after_prompt = await api('GET', '/api/agent/messages');
      report.flow.diagnostics = await api('GET', '/api/agent/diagnostics');
      await writeFile(join(logDir, 'dev-verify-chat.png'), (await contents.capturePage()).toPNG());

      // 隐私（PRD §11.2）：Key 只落 models.json；DB / 日志 / 审计 / 任何响应中不得出现
      const readMaybe = async (file) => { try { return await readFile(file); } catch { return null; } };
      const keyIn = async (file) => { const buffer = await readMaybe(file); return buffer !== null && buffer.includes(dummyKey); };
      const logFiles = await readdir(logDir).catch(() => []);
      const logsHaveKey = [];
      for (const file of logFiles.filter((name) => name.endsWith('.log'))) logsHaveKey.push([file, await keyIn(join(logDir, file))]);
      report.flow.privacy = {
        models_json_has_key: await keyIn(join(bossagentHome, 'agent', 'pi', 'models.json')),
        db_has_key: (await keyIn(join(bossagentHome, 'bossagent.db'))) || (await keyIn(join(bossagentHome, 'bossagent.db-wal'))),
        logs_have_key: logsHaveKey,
        responses_have_key: JSON.stringify(report.flow).includes(dummyKey),
      };
      report.flow.audit = await api('GET', '/api/audit?limit=20');

      // 设置页截图（顶部 + 滚动到底部）
      await contents.executeJavaScript(`(() => { const b = [...document.querySelectorAll('nav button')].find((el) => el.textContent.trim() === '设置'); b?.click(); })()`);
      await sleep(2000);
      await writeFile(join(logDir, 'dev-verify-settings.png'), (await contents.capturePage()).toPNG());
      await contents.executeJavaScript(`(() => { const el = document.querySelector('main .overflow-y-auto'); if (el) el.scrollTop = el.scrollHeight; })()`);
      await sleep(800);
      await writeFile(join(logDir, 'dev-verify-settings-bottom.png'), (await contents.capturePage()).toPNG());
    }
  } catch (error) {
    report.errors.push(String(error));
  }
  await mkdir(logDir, { recursive: true });
  await writeFile(join(logDir, 'dev-verify.json'), `${JSON.stringify(report, null, 2)}\n`);
  if (process.env.BOSSAGENT_DEV_VERIFY_QUIT === '1') app.quit();
}

// 关闭序列（ARCH §7.1、PRD §6.8、ADR-023）：POST /api/system/shutdown → Rust 自行停 Pi / sidecar 并刷日志 → 超时则 taskkill 进程树。
// （`POST /api/tasks/current/stop` 只停当前任务，不关应用，不能用于退出。）
async function stopBackend() {
  if (!backend || backend.exitCode !== null) return;
  try {
    await fetch(`${backendUrl}/api/system/shutdown`, {
      method: 'POST',
      headers: { [TOKEN_HEADER]: runtimeToken },
      signal: AbortSignal.timeout(STOP_TIMEOUT_MS),
    });
  } catch {
    // 请求失败也要在下面强制结束
  }
  const exited = new Promise((resolveExit) => backend.once('exit', resolveExit));
  await Promise.race([exited, sleep(BACKEND_EXIT_GRACE_MS)]);
  if (backend.exitCode !== null) return;
  if (process.platform === 'win32') {
    await new Promise((resolveKill) => {
      const taskkill = spawn('taskkill', ['/pid', String(backend.pid), '/t', '/f'], { windowsHide: true });
      taskkill.once('error', resolveKill);
      taskkill.once('exit', resolveKill);
    });
  } else {
    backend.kill('SIGTERM');
  }
}

app.whenReady().then(async () => {
  if (!hasSingleInstanceLock) return;
  try {
    await loadSettings();
    await startBackend();
    attachRuntimeTokenInjection();
    attachContentSecurityPolicy();
    bossLogin = createBossLogin({ BrowserWindow, session, backendUrl, runtimeToken, getMainWindow: () => mainWindow });
    await createWindow();
    await syncTray();
  } catch (error) {
    dialog.showErrorBox('BossAgent 无法启动', error instanceof Error ? error.message : String(error));
    isQuitting = true;
    await stopBackend();
    app.quit();
  }
});

ipcMain.handle('bossagent:settings:get', () => ({ supported: true, ...desktopSettings }));

ipcMain.handle('bossagent:boss-login:start', async (event, projectId) => {
  if (!trustedUrl(event.senderFrame?.url || '')) throw new Error('Untrusted boss-login request');
  if (!bossLogin) throw new Error('BOSS 登录尚未就绪');
  return bossLogin.start(projectId);
});

ipcMain.handle('bossagent:settings:set', async (_event, value) => {
  desktopSettings = normalizeSettings(value);
  await saveSettings();
  applyLoginItemSettings();
  await syncTray();
  if (!desktopSettings.keepRunningInTray && mainWindow && !mainWindow.isDestroyed() && !mainWindow.isVisible()) showMainWindow();
  return { supported: true, ...desktopSettings };
});

ipcMain.on('bossagent:theme-changed', (_event, theme) => {
  if (theme === 'dark' || theme === 'light') applyDesktopTheme(theme);
});

// 只允许打开 BOSSAGENT_HOME 内的路径（日志目录、方向工作区）
ipcMain.handle('bossagent:open-path', async (event, target) => {
  if (!trustedUrl(event.senderFrame?.url || '')) throw new Error('Untrusted open-path request');
  const home = resolve(bossagentHome);
  const abs = resolve(home, String(target));
  const rel = relative(home, abs);
  if (rel.startsWith('..') || isAbsolute(rel)) throw new Error('只能打开 BOSSAGENT_HOME 内的路径');
  const result = await shell.openPath(abs);
  if (result) throw new Error(result);
});

app.on('second-instance', showMainWindow);

app.on('before-quit', (event) => {
  if (isQuitting) return;
  event.preventDefault();
  isQuitting = true;
  const loginCleanup = bossLogin?.shutdown() ?? Promise.resolve();
  loginCleanup.finally(stopBackend).finally(() => app.quit());
});

app.on('window-all-closed', () => {
  if (!desktopSettings.keepRunningInTray) app.quit();
});
