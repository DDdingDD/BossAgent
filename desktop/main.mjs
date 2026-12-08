// BossAgent Electron 主进程（ARCH §5.3、§7.1、§8.6、§11.2、ADR-009）。
//
// 启动：单实例锁 → 运行时令牌 randomBytes(32)（只存在于本进程）→ 选空闲端口 → 以 env 契约 spawn Rust
// （backend/src/config.rs）→ 健康轮询 250 ms × 80 → webRequest 注入 X-BossAgent-Token（REST 与 ws:// 升级）
// 与 CSP → 下载只放行应用自身的诊断包（另存对话框）→ 加载渲染进程（打包版由 Rust 同源托管；dev 为 Vite）→ 托盘。
// 渲染进程永远拿不到令牌：不经 preload / IPC 暴露，不进 URL。

import { app, BrowserWindow, dialog, ipcMain, Menu, nativeImage, nativeTheme, session, shell, Tray } from 'electron';
import { randomBytes } from 'node:crypto';
import { spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { mkdir, readdir, readFile, writeFile } from 'node:fs/promises';
import { createServer } from 'node:net';
import { dirname, isAbsolute, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createBossLogin } from './boss-login.mjs';
import { isOwnDownload, safeDownloadName } from './download-policy.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const isPackaged = app.isPackaged;
const TOKEN_HEADER = 'X-BossAgent-Token';
const HEALTH_INTERVAL_MS = 250;
const HEALTH_ATTEMPTS = 80; // 250 ms × 80 = 20 s
const STOP_TIMEOUT_MS = 2500; // POST /api/system/shutdown
// 空闲时 Rust 的有序退出最长约 11 s（停 Pi ≤ 6 s · 停 sidecar ≤ 3 s · 等服务器排空 ≤ 2 s）；超过宽限才 taskkill 兜底
const BACKEND_EXIT_GRACE_MS = 12000;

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

// 下载（M6，ARCH §12.2）：应用里唯一的下载是设置页导出的诊断包。只放行应用自身发起的（download-policy.mjs），
// 不设 setSavePath，所以每次都弹「另存为」，只是带上默认落点（下载目录 + 服务端文件名）；其余一律取消。
function attachDownloadHandler() {
  const origins = [new URL(rendererUrl).origin, new URL(backendUrl).origin];
  session.defaultSession.on('will-download', (event, item) => {
    if (!isOwnDownload(item.getURL(), origins)) {
      event.preventDefault();
      return;
    }
    item.setSaveDialogOptions({ title: '保存诊断包', defaultPath: join(app.getPath('downloads'), safeDownloadName(item.getFilename())) });
  });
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

// 窗口 / 任务栏图标：打包版取 extraResources 里的 ICO（asar 内的文件不保证能按路径读成图标），dev 取仓库里生成的 PNG
// （desktop/scripts/make-icon.mjs）。读不到就不传，Windows 回落到 exe 自带的图标；托盘始终用 exe 自带的图标。
function appIcon() {
  const path = isPackaged ? join(process.resourcesPath, 'app-icon.ico') : join(here, 'build', 'icon.png');
  if (!existsSync(path)) return undefined;
  const image = nativeImage.createFromPath(path);
  return image.isEmpty() ? undefined : image;
}

async function createWindow() {
  const initial = nativeTheme.shouldUseDarkColors ? 'dark' : 'light';
  const icon = appIcon();
  mainWindow = new BrowserWindow({
    width: 1440,
    height: 960,
    minWidth: 1120,
    minHeight: 720,
    show: false,
    ...(icon ? { icon } : {}),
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

// 验证钩子（ARCH §14.1 验证项 #1，仅当设置 BOSSAGENT_DEV_VERIFY=1|flow|settings|chat 时生效；dev 与打包版均可）：
// 渲染进程全局对象 / 存储 / 源码中不得出现运行时令牌字面量；REST 与 ws:// 升级请求带令牌由 Rust 日志记录。
// flow 模式额外走一遍"无模型 → 配置 provider → 选模型 → 对话"链路（需要本机 Pi）。
// settings 模式（M6 阶段门走查，配合临时 BOSSAGENT_HOME）走一遍设置页背后的 REST 并截取各分区与导入对话框，
// 末尾选一个模型下发 /bossagent:health（handled 命令，不调用模型），把「Pi 与环境」检测表与对话页顶栏的工具数记进报告（阶段 C 的打包版走查）。
// chat 模式（M6 阶段门 B，同样配合临时 BOSSAGENT_HOME）走一遍对话页：首启引导清单、断流后的自动重试折叠与失败横幅，
// 再经 webContents.debugger 往页面装一层 window.fetch 替身，把票据 / 面试 / 会话 / 未读 / 岗位的只读 GET 换成合成数据后走查确认卡片与恢复横幅。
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

    // 等 Pi 拉起到稳定态（Spawning → NoModel / Ready / Crashed）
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

    if (process.env.BOSSAGENT_DEV_VERIFY === 'flow') {
      report.flow = {};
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

    if (process.env.BOSSAGENT_DEV_VERIFY === 'settings') {
      // M6 阶段门 A 走查：设置键、分方向登录态、审计筛选翻页、数据目录、诊断包、「从我的 Pi 配置导入」全部经 REST 走一遍，
      // 再把设置页各分区与导入对话框截图。应当配合临时 BOSSAGENT_HOME 运行；导入源是临时目录里的假配置，
      // 对话框的预览 / 导入请求经渲染进程 fetch 改写到该目录——自动化走查不读取真实的 ~/.pi/agent。
      // 「导出诊断包」会弹另存对话框（需要人工操作），这里只经 REST 验证诊断包本身。
      report.settings = {};
      const out = report.settings;
      out.project = await api('POST', '/api/projects', { name: '走查方向' });
      out.state_stable = await stable();
      out.settings_put = await api('PUT', '/api/settings', {
        'throttle.min_interval_s': 75,
        'throttle.daily_greetings': 12,
        'cdp.port': 9340,
        'chromedriver.port': 9520,
        'chromedriver.path': '',
      });
      out.settings_bad = await api('PUT', '/api/settings', { 'throttle.min_interval_s': 5 });
      out.settings_put_again = await api('PUT', '/api/settings', { 'throttle.min_interval_s': 80 });
      const projectId = out.project.body?.data?.id;
      out.login_state = await api('GET', `/api/login-state?project_id=${projectId ?? ''}`);
      out.login_state_no_project = await api('GET', '/api/login-state?project_id=99999');
      // 审计查看器：动作前缀 + 结果筛选、键集翻页、非法游标
      const auditQuery = '/api/audit?action=settings.&result=ok&limit=1';
      const page1 = await api('GET', auditQuery);
      const cursor = page1.body?.data?.next_cursor;
      out.audit = {
        page1,
        page2: cursor ? await api('GET', `${auditQuery}&cursor=${cursor}`) : null,
        bad_cursor: await api('GET', '/api/audit?cursor=0'),
      };
      out.paths = await api('GET', '/api/workspace/paths');
      // 诊断包：只记录状态与响应头，内容不入报告
      const zip = await fetch(`${backendUrl}/api/diagnostics`, { headers: { [TOKEN_HEADER]: runtimeToken } });
      out.diagnostics = {
        status: zip.status,
        content_type: zip.headers.get('content-type'),
        disposition: zip.headers.get('content-disposition'),
        cache_control: zip.headers.get('cache-control'),
        bytes: (await zip.arrayBuffer()).byteLength,
      };
      // 从我的 Pi 配置导入：临时源目录（假 Key）→ 预览 → 导入 → 全部跳过 → 拒绝 OAuth
      const sourceDir = join(bossagentHome, 'verify-pi-source');
      const literalKey = `verify-literal-${randomBytes(6).toString('hex')}`;
      const authKey = `verify-auth-${randomBytes(6).toString('hex')}`;
      await mkdir(sourceDir, { recursive: true });
      await writeFile(
        join(sourceDir, 'models.json'),
        JSON.stringify({
          providers: {
            'verify-custom': { baseUrl: 'http://127.0.0.1:9/v1', api: 'openai-completions', apiKey: literalKey, models: [{ id: 'm1', name: '模型一' }] },
            'verify-local': { baseUrl: 'http://127.0.0.1:11434/v1', api: 'openai-completions', models: [{ id: 'llama' }] },
            anthropic: { models: [{ id: 'claude-keep' }] },
            'has space': { apiKey: 'k' },
          },
        }),
      );
      await writeFile(
        join(sourceDir, 'auth.json'),
        JSON.stringify({ openai: { type: 'api_key', key: authKey }, google: { type: 'oauth', access: 'a', refresh: 'r', expires: 1 } }),
      );
      const picks = [{ id: 'verify-custom' }, { id: 'openai' }, { id: 'verify-local' }];
      out.import_preview = await api('POST', '/api/agent/config-import/preview', { source_dir: sourceDir });
      out.import_apply = await api('POST', '/api/agent/config-import/apply', { source_dir: sourceDir, picks });
      out.import_apply_again = await api('POST', '/api/agent/config-import/apply', { source_dir: sourceDir, picks });
      out.import_apply_refused = await api('POST', '/api/agent/config-import/apply', { source_dir: sourceDir, picks: [{ id: 'google' }] });
      out.import_apply_empty = await api('POST', '/api/agent/config-import/apply', { source_dir: sourceDir, picks: [] });
      out.providers_after_import = await api('GET', '/api/agent/providers');
      out.state_after_import = await stable();
      out.audit_import = await api('GET', '/api/audit?action=pi.config.import');
      // 隐私：任何响应里都只有打码值
      const outText = JSON.stringify(out);
      out.privacy = { literal_key_leaked: outText.includes(literalKey), auth_key_leaked: outText.includes(authKey) };

      // 设置页各分区截图：渲染进程里的未捕获错误与页面状态一并入报告（截图为空 / 不变时据此判断）
      await contents.executeJavaScript(`(() => {
        window.__verifyErrors = [];
        window.addEventListener('error', (event) => window.__verifyErrors.push(String(event.message)));
        window.addEventListener('unhandledrejection', (event) => window.__verifyErrors.push(String(event.reason)));
        const b = [...document.querySelectorAll('nav button')].find((el) => el.textContent.trim() === '设置');
        if (b) b.click();
      })()`);
      /** 轮询渲染进程里的布尔表达式（每 300 ms 一次），超时返回 false。 */
      const waitFor = async (expression, timeoutMs) => {
        const deadline = Date.now() + timeoutMs;
        while (Date.now() < deadline) {
          if (await contents.executeJavaScript(`Boolean(${expression})`)) return true;
          await sleep(300);
        }
        return false;
      };
      const pageState = async () => ({
        visibility: await contents.executeJavaScript('document.visibilityState'),
        text_length: await contents.executeJavaScript('document.body.innerText.length'),
        dialog_rows: await contents.executeJavaScript(`document.querySelectorAll('[role="dialog"] li').length`),
        errors: await contents.executeJavaScript('window.__verifyErrors'),
      });
      const shots = [];
      const states = {};
      const shoot = async (name) => {
        const file = join(logDir, `dev-verify-settings-${name}.png`);
        await writeFile(file, (await contents.capturePage()).toPNG());
        shots.push(file);
        states[name] = await pageState();
      };
      const scrollTo = async (title) => {
        await contents.executeJavaScript(`(() => { const h = [...document.querySelectorAll('h2')].find((el) => el.textContent.trim() === ${JSON.stringify(title)}); if (h) h.scrollIntoView({ block: 'start' }); })()`);
        await sleep(700);
      };
      out.settings_page_rendered = await waitFor(`[...document.querySelectorAll('h2')].some((el) => el.textContent.trim() === '模型')`, 20_000);
      await sleep(1500);
      await shoot('1-model');
      // 「Pi 与环境」检测表：随包 worker.exe 时「采集 sidecar」与「Python」两行随打包方式变化（PRD F-09-01），文字入报告
      // （说明列带 truncate，innerText 不含被截断列的文字，这里取 textContent）
      await scrollTo('Pi 与环境');
      await shoot('1b-pi-env');
      out.pi_section_text = await contents.executeJavaScript(
        `(([...document.querySelectorAll('h2')].find((el) => el.textContent.trim() === 'Pi 与环境')?.closest('section') ?? { textContent: '' }).textContent.replace(/\\s+/g, ' ').trim())`,
      );
      await scrollTo('BOSS 直聘');
      await shoot('2-login');
      await scrollTo('沟通与浏览器');
      await shoot('3-messaging');
      // 「沟通与浏览器」走真实界面路径：越界值就地提示且不能保存 → 合法值保存 → REST 读回
      const setMessagingInputs = async (values) => {
        await contents.executeJavaScript(`(() => {
          const section = [...document.querySelectorAll('h2')].find((el) => el.textContent.trim() === '沟通与浏览器').closest('section');
          const inputs = [...section.querySelectorAll('input')];
          const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
          const values = ${JSON.stringify(values)};
          inputs.forEach((input, index) => {
            if (values[index] === undefined) return;
            setter.call(input, values[index]);
            input.dispatchEvent(new Event('input', { bubbles: true }));
          });
        })()`);
        await sleep(400);
      };
      const messagingSection = `[...document.querySelectorAll('h2')].find((el) => el.textContent.trim() === '沟通与浏览器').closest('section')`;
      await setMessagingInputs({ 0: '5' });
      out.messaging_invalid_hint = await waitFor(`${messagingSection}.innerText.includes('请输入 30–3600 之间的整数')`, 5000);
      out.messaging_save_disabled_when_invalid = await waitFor(`[...${messagingSection}.querySelectorAll('button')].some((el) => el.textContent.trim() === '保存' && el.disabled)`, 5000);
      await shoot('3b-messaging-invalid');
      await setMessagingInputs({ 0: '90', 1: '15', 2: '9350', 3: '9525', 4: '' });
      await contents.executeJavaScript(`(() => { const btn = [...${messagingSection}.querySelectorAll('button')].find((el) => el.textContent.trim() === '保存' && !el.disabled); if (btn) btn.click(); })()`);
      out.messaging_saved_through_ui = await waitFor(`${messagingSection}.innerText.includes('没有未保存的修改')`, 20_000);
      await sleep(1500);
      out.settings_after_ui_save = await api('GET', '/api/settings');
      await shoot('3c-messaging-saved');
      await scrollTo('平台写熔断');
      await shoot('4-breaker');
      await scrollTo('诊断');
      await shoot('5-diagnostics');
      await scrollTo('数据与备份');
      await shoot('6-data');
      await scrollTo('审计日志');
      await shoot('7-audit');

      // 导入对话框：渲染进程发出的预览 / 导入请求若没有 source_dir，改写成临时源目录
      await contents.executeJavaScript(`(() => {
        const real = window.fetch.bind(window);
        const source = ${JSON.stringify(sourceDir)};
        const isImport = (url) => url.endsWith('/api/agent/config-import/preview') || url.endsWith('/api/agent/config-import/apply');
        window.fetch = (input, init) => {
          const url = typeof input === 'string' ? input : (input && input.url) || '';
          if (typeof init === 'object' && init !== null && typeof init.body === 'string' && isImport(url)) {
            let body = {};
            try { body = JSON.parse(init.body); } catch {}
            if (!body.source_dir) return real(input, { ...init, body: JSON.stringify({ ...body, source_dir: source }) });
          }
          return real(input, init);
        };
        const b = [...document.querySelectorAll('button')].find((el) => el.textContent.trim() === '从我的 Pi 配置导入…');
        if (b) b.click();
      })()`);
      out.import_dialog_previewed = await waitFor(`document.querySelectorAll('[role="dialog"] li').length > 0`, 20_000);
      await sleep(800);
      await shoot('8-import-dialog');
      out.import_dialog_text = await contents.executeJavaScript(`(document.querySelector('[role="dialog"]') || { innerText: '' }).innerText`);
      // 勾选一个已配置的自定义 provider（覆盖导入）→ 导入 → 结果摘要
      await contents.executeJavaScript(`(() => {
        const dialog = document.querySelector('[role="dialog"]');
        const row = dialog ? [...dialog.querySelectorAll('li')].find((el) => el.textContent.includes('verify-custom')) : null;
        const box = row ? row.querySelector('input[type=checkbox]') : null;
        if (box) box.click();
      })()`);
      out.import_button_enabled = await waitFor(`[...document.querySelectorAll('[role="dialog"] button')].some((el) => el.textContent.trim().startsWith('导入所选') && !el.disabled)`, 5000);
      await contents.executeJavaScript(`(() => {
        const dialog = document.querySelector('[role="dialog"]');
        const btn = dialog ? [...dialog.querySelectorAll('button')].find((el) => el.textContent.trim().startsWith('导入所选') && !el.disabled) : null;
        if (btn) btn.click();
      })()`);
      out.import_dialog_done = await waitFor(`(document.querySelector('[role="dialog"]') || { innerText: '' }).innerText.includes('已覆盖')`, 20_000);
      await sleep(800);
      await shoot('9-import-done');
      out.import_done_text = await contents.executeJavaScript(`(document.querySelector('[role="dialog"]') || { innerText: '' }).innerText`);
      await contents.executeJavaScript(`(() => {
        const dialog = document.querySelector('[role="dialog"]');
        const btn = dialog ? [...dialog.querySelectorAll('button')].find((el) => el.textContent.trim() === '关闭') : null;
        if (btn) btn.click();
        const h = document.querySelector('h2');
        if (h) h.scrollIntoView({ block: 'start' });
      })()`);
      await sleep(3000);
      await shoot('10-model-after');
      out.model_section_text = await contents.executeJavaScript(`(document.querySelector('main section') || { innerText: '' }).innerText`);
      // 声明的工具数（对话页顶栏）：选一个已导入的模型后下发 handled 命令 /bossagent:health（不调用模型），快照带 health_tools
      out.set_model = await api('PUT', '/api/agent/model', { provider: 'verify-custom', model_id: 'm1' });
      out.state_with_model = (await stable()).body?.data?.status;
      out.health_prompt = await api('POST', '/api/agent/prompt', { message: '/bossagent:health' });
      out.health_tools = null;
      for (let i = 0; i < 40; i += 1) {
        const state = await api('GET', '/api/agent/state');
        if (state.body?.data?.health_tools !== undefined) {
          out.health_tools = state.body.data.health_tools;
          break;
        }
        await sleep(500);
      }
      await contents.executeJavaScript(`(() => { const b = [...document.querySelectorAll('nav button')].find((el) => el.textContent.trim().startsWith('对话')); if (b) b.click(); })()`);
      await sleep(1500);
      await shoot('11-chat-header');
      out.chat_header_text = await contents.executeJavaScript(
        `[...document.querySelectorAll('header')].map((el) => el.innerText.replace(/\\s+/g, ' ').trim()).join(' | ')`,
      );
      out.screenshots = shots;
      out.page_states = states;
      out.audit_tail = await api('GET', '/api/audit?limit=8');
    }

    if (process.env.BOSSAGENT_DEV_VERIFY === 'chat') {
      // M6 阶段门 B 走查（配合临时 BOSSAGENT_HOME）：首启引导清单 → 不可达 Base URL 断流后的自动重试折叠与失败横幅 →
      // 确认卡片 → 岗位未读徽标与抽屉 → 面试页与对话页的「回到面试」。全程不点登录对话框的登录按钮（它自动聚焦，也不发任何按键）、
      // 不批准 / 拒绝票据、不启动采集、不点「回到面试 / 放弃 / 重试通知」。
      // 票据、进行中的面试、岗位与未读没有不依赖真实模型与真实登录的产生路径（票据只由 Agent 工具预览或已登录岗位的预览签发，
      // 面试只由 Agent 创建），筛选项元数据在没有缓存时会在线拉取：这几项改由主进程经 webContents.debugger 的
      // Page.addScriptToEvaluateOnNewDocument 在页面脚本之前装一层 window.fetch 替身——命中的只读 GET 应答合成数据，其余请求原样
      // 放行；替身只在本次走查的页面里有效，渲染进程代码不变，重载页面后自动重新安装。不用 CDP Fetch.fulfillRequest：
      // Electron 37 的 webRequest 代理（ProxyingURLLoaderFactory）对渲染进程请求一律走 header-client 模式，转发应答时只保留
      // 网络服务经 header client 送来的响应头；请求阶段合成的应答到不了网络服务，页面拿到的响应没有头（status 0、无 Content-Type）。
      report.chat = {};
      const out = report.chat;
      const consoleErrors = [];
      contents.on('console-message', (...args) => {
        // Electron 35+ 传事件对象；旧签名是 (event, level, message, …)
        const first = args[0];
        const detail = first && typeof first === 'object' && 'level' in first ? first : { level: args[1], message: args[2] };
        if (detail.level === 'error' || detail.level === 3) consoleErrors.push(String(detail.message ?? '').slice(0, 300));
      });
      const installErrorListeners = () =>
        contents.executeJavaScript(`(() => {
          window.__verifyErrors = window.__verifyErrors || [];
          if (window.__verifyErrorsInstalled) return;
          window.__verifyErrorsInstalled = true;
          window.addEventListener('error', (event) => window.__verifyErrors.push(String(event.message)));
          window.addEventListener('unhandledrejection', (event) => window.__verifyErrors.push(String(event.reason)));
        })()`);
      /** 轮询渲染进程里的布尔表达式（每 300 ms 一次），超时返回 false。 */
      const waitFor = async (expression, timeoutMs) => {
        const deadline = Date.now() + timeoutMs;
        while (Date.now() < deadline) {
          if (await contents.executeJavaScript(`Boolean(${expression})`)) return true;
          await sleep(300);
        }
        return false;
      };
      const squash = (text) => String(text ?? '').replace(/\s+/g, ' ').trim();
      const mainText = () => contents.executeJavaScript(`(document.querySelector('main') || { innerText: '' }).innerText`);
      const navText = () => contents.executeJavaScript(`[...document.querySelectorAll('nav button')].map((el) => el.textContent.trim()).join(' | ')`);
      const checklist = () =>
        contents.executeJavaScript(`(() => {
          const list = document.querySelector('[data-testid="onboarding-checklist"]');
          if (!list) return null;
          return {
            text: list.innerText.replace(/\\s+/g, ' ').trim(),
            steps: [...list.querySelectorAll('li')].map((li) => ({
              text: li.innerText.replace(/\\s+/g, ' ').trim(),
              button: li.querySelector('button')?.textContent.trim() ?? null,
              primary: Boolean(li.querySelector('button.bg-accent')),
            })),
          };
        })()`);
      /** 点导航项（「对话」带待确认徽标时文本是「对话N」，按前缀匹配）。 */
      const clickNav = async (label) => {
        const clicked = await contents.executeJavaScript(`(() => {
          const button = [...document.querySelectorAll('nav button')].find((el) => el.textContent.trim().startsWith(${JSON.stringify(label)}));
          if (button) button.click();
          return Boolean(button);
        })()`);
        await sleep(800);
        return clicked;
      };
      /** 点 selector 里文字恰好是 label 的第一个按钮（'*' = 整个文档）。 */
      const clickButton = async (selector, label) => {
        const scope = selector === '*' ? 'document' : `document.querySelector(${JSON.stringify(selector)})`;
        const clicked = await contents.executeJavaScript(`(() => {
          const button = ${scope} ? [...${scope}.querySelectorAll('button')].find((el) => el.textContent.trim() === ${JSON.stringify(label)}) : null;
          if (button) button.click();
          return Boolean(button);
        })()`);
        await sleep(600);
        return clicked;
      };
      const shots = [];
      const shoot = async (name) => {
        await sleep(500);
        const file = join(logDir, `dev-verify-chat-${name}.png`);
        await writeFile(file, (await contents.capturePage()).toPNG());
        shots.push(file);
      };
      /** 把第 index 个元素滚进视口（确认卡片列表自身可滚动）。 */
      const scrollIntoView = (selector, index) =>
        contents.executeJavaScript(`(() => { const el = document.querySelectorAll(${JSON.stringify(selector)})[${index}]; if (el) el.scrollIntoView({ block: 'nearest' }); })()`);
      /** 失败横幅（含「重新发送上一条」的那一块）的文字。 */
      const failureBannerText = () =>
        contents.executeJavaScript(`(() => {
          const button = [...document.querySelectorAll('main button')].find((el) => el.textContent.trim() === '重新发送上一条');
          return button ? button.parentElement.parentElement.innerText.replace(/\\s+/g, ' ').trim() : null;
        })()`);
      /** 等 Agent 回到 Ready 且不在生成：Pi 自动重试期间状态一直是 streaming。 */
      const waitReady = async () => {
        for (let i = 0; i < 240; i += 1) {
          const state = await api('GET', '/api/agent/state');
          if (state.body?.data?.status === 'ready' && !state.body?.data?.is_streaming) return true;
          await sleep(500);
        }
        return false;
      };
      const errorMessages = async () => {
        const messages = (await api('GET', '/api/agent/messages')).body?.data?.messages ?? [];
        return {
          total: messages.length,
          assistant_errors: messages.filter((message) => message.role === 'assistant' && message.stopReason === 'error').length,
        };
      };
      /** 最后一条出错助手消息的原文（历史接口里取）。 */
      const lastErrorText = async () =>
        ((await api('GET', '/api/agent/messages')).body?.data?.messages ?? []).filter((message) => message.role === 'assistant' && message.stopReason === 'error').at(-1)?.errorMessage ?? '';
      /** 消息列表里可见的错误条目数：助手条目都有一个头像（title 是本地化的「BossAgent」），其面板里出现错误原文的算一条；失败横幅不在条目里。 */
      const errorEntries = (text) =>
        contents.executeJavaScript(`[...document.querySelectorAll('main div[title="BossAgent"]')].filter((avatar) => [...avatar.parentElement.querySelectorAll('*')].some((el) => el.children.length === 0 && el.textContent.trim() === ${JSON.stringify(text)})).length`);

      // ---- 首启引导清单：没有方向时只有创建卡片；建方向后列出剩余步骤，「去处理」只导航 ----
      await installErrorListeners();
      out.no_project_card = await waitFor(`[...document.querySelectorAll('h2')].some((el) => el.textContent.trim() === '还没有求职方向')`, 20_000);
      out.checklist_without_project = await checklist();
      await shoot('0-no-project');
      // 经对话页的创建卡片建方向（清单第一步「去创建」指向的就是它）；Pi 随后在该方向里拉起 → NoModel
      await contents.executeJavaScript(`(() => {
        const input = document.querySelector('main input');
        if (!input) return;
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(input, '对话走查');
        input.dispatchEvent(new Event('input', { bubbles: true }));
      })()`);
      await sleep(400);
      out.project_created_through_ui = await clickButton('main', '新建方向');
      out.project = (await api('GET', '/api/projects/current')).body?.data ?? null;
      const projectId = out.project?.id ?? null;
      out.state_after_project = (await stable()).body?.data?.status ?? null;
      out.checklist_shown = await waitFor(`(document.querySelector('[data-testid="onboarding-checklist"]')?.innerText || '').includes('还差 3 步')`, 60_000);
      out.checklist = await checklist();
      // 清单可见且「选择模型」未完成时由清单代替 NoModel 横幅
      out.no_model_banner_hidden_by_checklist = !(await mainText()).includes('尚未配置模型');
      await shoot('1-onboarding');
      out.go_settings = await clickButton('[data-testid="onboarding-checklist"]', '去设置');
      out.settings_model_section = await waitFor(`[...document.querySelectorAll('h2')].some((el) => el.textContent.trim() === '模型')`, 20_000);
      await shoot('2-onboarding-go-settings');
      await clickNav('对话');
      // 登录对话框只看不点登录：主按钮自动聚焦，Enter 也不会发出（本走查不派发任何按键事件），只点「取消」
      out.go_login = await clickButton('[data-testid="onboarding-checklist"]', '去登录');
      out.login_dialog_shown = await waitFor(`Boolean(document.querySelector('[role="dialog"]'))`, 10_000);
      out.login_dialog_text = squash(await contents.executeJavaScript(`(document.querySelector('[role="dialog"]') || { innerText: '' }).innerText`));
      await shoot('3-onboarding-login-dialog');
      out.login_dialog_cancelled = await clickButton('[role="dialog"]', '取消');
      out.login_dialog_closed = await waitFor(`!document.querySelector('[role="dialog"]')`, 10_000);
      out.go_upload = await clickButton('[data-testid="onboarding-checklist"]', '去上传');
      out.profile_tab_selected = await waitFor(
        `[...document.querySelectorAll('[role="tab"]')].some((el) => el.textContent.trim() === '档案' && el.getAttribute('aria-selected') === 'true')`,
        20_000,
      );
      await shoot('4-onboarding-go-upload');
      await clickNav('对话');
      // 「不再提示」：清单隐藏，NoModel 横幅回到对话页；键按方向记在 localStorage
      out.dismiss = await clickButton('[data-testid="onboarding-checklist"]', '不再提示');
      out.checklist_hidden_after_dismiss = await waitFor(`!document.querySelector('[data-testid="onboarding-checklist"]')`, 10_000);
      out.no_model_banner_back = await waitFor(`(document.querySelector('main')?.innerText || '').includes('尚未配置模型')`, 10_000);
      out.dismiss_keys = await contents.executeJavaScript(`Object.keys(localStorage).filter((key) => key.startsWith('bossagent.onboarding.dismissed.'))`);
      await shoot('5-onboarding-dismissed');
      // 清掉「不再提示」后重挂对话页（键只在挂载 / 切方向时读取）；先不去岗位页——筛选项元数据要在拦截生效后才允许请求
      await contents.executeJavaScript(`Object.keys(localStorage).filter((key) => key.startsWith('bossagent.onboarding.dismissed.')).forEach((key) => localStorage.removeItem(key))`);
      await clickNav('面试');
      await clickNav('对话');
      out.checklist_restored = await waitFor(`(document.querySelector('[data-testid="onboarding-checklist"]')?.innerText || '').includes('还差 3 步')`, 20_000);
      // 不可达 Base URL 的假 provider（与 flow 模式同一配方）：清单的「选择模型」随之完成，对话页随后用它断流
      out.upsert_provider = (await api('PUT', '/api/agent/providers/verify-dummy', {
        api_key: `verify-key-${randomBytes(8).toString('hex')}`,
        base_url: 'http://127.0.0.1:9/v1',
        api: 'openai-completions',
        models: [{ id: 'dummy-model', name: 'Dummy' }],
      })).status;
      out.state_after_provider = (await stable()).body?.data?.status ?? null;
      out.set_model = (await api('PUT', '/api/agent/model', { provider: 'verify-dummy', model_id: 'dummy-model' })).status;
      out.state_after_model = (await stable()).body?.data?.status ?? null;
      out.checklist_model_done = await waitFor(`(document.querySelector('[data-testid="onboarding-checklist"]')?.innerText || '').includes('还差 2 步')`, 30_000);
      out.checklist_after_model = await checklist();
      out.no_model_banner_gone = !(await mainText()).includes('尚未配置模型');
      await shoot('6-onboarding-model-done');

      // ---- 断流：连接被拒 → Pi 自动重试（实时显示「自动重试中」）→ 折叠成一条错误 + 失败横幅 ----
      out.prompt = (await api('POST', '/api/agent/prompt', { message: '你好，请介绍一下你自己' })).status;
      out.retry_pill_seen = await waitFor(`(document.querySelector('main')?.innerText || '').includes('自动重试中')`, 15_000);
      if (out.retry_pill_seen) {
        out.retry_pill_text = squash(await mainText()).match(/自动重试中（[^）]*）/)?.[0] ?? null;
        await shoot('7-retrying');
      }
      out.ready_after_prompt = await waitReady();
      await sleep(1000);
      out.fold_notes = squash(await mainText()).match(/已自动重试 \d+ 次[^ ]*/g) ?? [];
      out.failure_banner = await failureBannerText();
      out.error_bubbles = await contents.executeJavaScript(`[...document.querySelectorAll('main')].flatMap((main) => [...main.querySelectorAll('*')].filter((el) => el.children.length === 0 && el.textContent.trim() === '出错了')).length`);
      out.messages_after_prompt = await errorMessages();
      // 实时流里这次失败是 4 条出错消息（首次 + 3 次重试），折叠后只该剩 1 条可见错误条目
      out.error_entries = await errorEntries(await lastErrorText());
      await shoot('8-failure-banner');
      // 「重新发送上一条」→ 再次断流 → 横幅重新出现（关闭状态按消息数 + 错误原文记）→ 用横幅上的关闭按钮收起
      out.resend_clicked = await clickButton('main', '重新发送上一条');
      out.ready_after_resend = await waitReady();
      await sleep(800);
      out.failure_banner_after_resend = await failureBannerText();
      out.banner_close_clicked = await contents.executeJavaScript(`(() => {
        const button = [...document.querySelectorAll('main button')].find((el) => el.textContent.trim() === '重新发送上一条');
        const close = button ? button.parentElement.querySelector('button[title="关闭"]') : null;
        if (close) close.click();
        return Boolean(close);
      })()`);
      out.banner_closed = await waitFor(`![...document.querySelectorAll('main button')].some((el) => el.textContent.trim() === '重新发送上一条')`, 10_000);
      out.messages_after_resend = await errorMessages();

      // ---- 页面内 fetch 替身（主进程经 debugger 注入）：合成票据 / 面试 / 会话 / 未读 / 岗位，然后重载页面让挂载时的读取都走替身 ----
      const now = Date.now();
      const iso = (offsetMs) => new Date(now + offsetMs).toISOString();
      const projectTarget = { name: '对话走查', project_id: projectId };
      const jobTitle = '走查岗位（合成数据）';
      const jobTarget = { ...projectTarget, job_id: 4242, company: '示例科技', title: jobTitle, salary_text: '20-30K' };
      /** 票据的有效期递增：对话页按 expires_at 升序排列卡片。 */
      const ticket = (n, action, status, preview, extra = {}) => ({
        id: `verify-${n}`,
        action,
        project_id: projectId,
        job_id: null,
        origin: 'agent',
        status,
        fingerprint: `verify-fingerprint-${n}`,
        reject_reason: status === 'rejected' ? 'user_rejected' : null,
        expires_at: iso(8 * 60_000 + n * 1000),
        preview,
        ...extra,
      });
      const tickets = [
        ticket(1, 'start_collection', 'pending', {
          action: 'start_collection',
          title: '开始采集岗位',
          target: projectTarget,
          params: { keywords: ['Rust', '后端'], cities: { 北京: 101010100 }, filters: { experience: '104' }, min_salary: 20, limits: { new_job_target: 30, max_jobs: 200, max_scrolls: 40 }, blacklist: { keywords: ['外包'], companies: [] } },
          impact: '将按这个方向的配置启动浏览器采集 BOSS 直聘岗位（走查合成票据，不会执行）。',
          warnings: [],
        }),
        ticket(2, 'save_job_assessments', 'pending', {
          action: 'save_job_assessments',
          title: '保存 2 条岗位评估',
          target: jobTarget,
          params: { assessments: [{ job_id: 4242, verdict: 'recommend' }, { job_id: 4244, verdict: 'review' }] },
          impact: '评估写入岗位库，岗位列表按结论排序。',
          warnings: ['岗位 #4243 不存在，已跳过 1 条'],
          items: [
            { job_id: 4242, company: '示例科技', title: jobTitle, verdict: 'recommend', covered: ['P-1'] },
            { job_id: 4244, company: '另一家公司', title: '第二个岗位（合成数据）', verdict: 'review', covered: [] },
          ],
        }, { job_id: 4242 }),
        ticket(3, 'upsert_profile_items', 'pending', {
          action: 'upsert_profile_items',
          title: '新增 2 条档案项',
          target: { ...projectTarget, file_name: '简历.md', resume_version: 1 },
          params: { resume_id: 1, items: [{ label: '五年 Rust 开发经验', kind: 'skill', source_quote: '五年 Rust 开发经验' }, { label: '某某大学 本科', kind: 'education', source_quote: '某某大学 本科' }] },
          impact: '档案项写入后仍需在简历页确认才生效。',
          warnings: [],
        }),
        ticket(4, 'create_interview', 'pending', {
          action: 'create_interview',
          title: '开始一场模拟面试',
          target: jobTarget,
          params: {
            job_id: 4242,
            mode: 'technical',
            mode_label: '技术面',
            difficulty: 'advanced',
            difficulty_label: '进阶',
            question_target: 8,
            based_on_resume: true,
            dimensions: [{ key: 'basics', name: '基础知识', weight: 40 }, { key: 'project', name: '项目经验', weight: 40 }, { key: 'communication', name: '表达沟通', weight: 20 }],
          },
          impact: '面试创建后立即开始，问答记录在「面试」页查看。',
          warnings: [],
        }, { job_id: 4242 }),
        ticket(5, 'send_message', 'pending', {
          action: 'send_message',
          title: '向 HR 发送消息',
          channel: 'mqtt',
          target: { job_id: 4242, company: '示例科技', title: jobTitle, boss_job_id: 'synthetic-boss-job-id', aligned: true },
          params: { job_id: 4242, channel: 'mqtt', text: '您好，我对这个岗位很感兴趣，方便进一步沟通吗？（走查合成文本，不会发送）' },
          impact: '批准后将通过 MQTT 通道真实发送到你的 BOSS 账号。',
          warnings: [],
        }, { job_id: 4242 }),
        ticket(6, 'request_login', 'approved', {
          action: 'request_login',
          title: '请求登录 BOSS 直聘',
          target: projectTarget,
          params: {},
          impact: '批准后由 Agent 重放：打开登录对话框。',
          warnings: [],
        }),
        ticket(7, 'create_project', 'rejected', {
          action: 'create_project',
          title: '创建求职方向',
          target: { name: '新方向（合成数据）' },
          params: { name: '新方向（合成数据）' },
          impact: '将创建一个新的求职方向。',
          warnings: [],
        }),
      ];
      const jobBrief = { id: 4242, title: jobTitle, company: '示例科技', city: '上海', salary_text: '20-30K' };
      const dimensions = [
        { key: 'basics', name: '基础知识', weight: 40 },
        { key: 'project', name: '项目经验', weight: 40 },
        { key: 'communication', name: '表达沟通', weight: 20 },
      ];
      const interview = {
        id: 777,
        project_id: projectId,
        job_id: 4242,
        job: jobBrief,
        mode: 'technical',
        difficulty: 'advanced',
        question_target: 8,
        status: 'active',
        // 绑定在别的 Pi 会话上：当前会话里应看到「回到面试」横幅
        pi_session_id: 'verify-other-session',
        asked: 3,
        answered: 2,
        hint_count: 1,
        skip_count: 1,
        total_score: null,
        started_at: iso(-10 * 60_000),
        ended_at: null,
      };
      const interviewDetail = {
        ...interview,
        plan: { dimensions, based_on_resume: true },
        report: null,
        messages: [
          { id: 1, role: 'interviewer', kind: 'question', question_no: 1, content: '请介绍一下你最近负责的一个项目。', created_at: iso(-9 * 60_000) },
          { id: 2, role: 'candidate', kind: 'answer', question_no: 1, content: '（合成回答）我最近在做一个本地优先的桌面应用。', created_at: iso(-8 * 60_000) },
          { id: 3, role: 'interviewer', kind: 'question', question_no: 2, content: '这个项目里最难的技术决策是什么？', created_at: iso(-7 * 60_000) },
          { id: 4, role: 'system', kind: 'skip', question_no: 2, content: '已跳过这一题', created_at: iso(-6 * 60_000) },
          { id: 5, role: 'interviewer', kind: 'question', question_no: 3, content: '如果重做一次，你会改哪里？', created_at: iso(-5 * 60_000) },
        ],
      };
      const job = {
        id: 4242,
        project_id: projectId,
        boss_job_id: 'synthetic-boss-job-id',
        encrypt_job_id: null,
        title: jobTitle,
        company: '示例科技',
        city: '上海',
        district: '浦东新区',
        salary_text: '20-30K',
        salary_avg: 25,
        salary_tier: '20-30K',
        experience: '3-5年',
        degree: '本科',
        skills: ['Rust', 'TypeScript', 'Axum'],
        brand: { industry: '互联网', scale: '100-499人', stage: '不需要融资' },
        hr: { name: '李女士', title: 'HR' },
        url: '',
        security_id: '',
        coarse_score: 72,
        coarse_confidence: 'medium',
        fit_level: '可以看看',
        coarse_reasons: null,
        live_status: 'open',
        is_new: false,
        first_seen_at: iso(-60 * 60_000),
        last_seen_at: iso(-60 * 60_000),
        similarity_key: null,
      };
      const related = { candidate: null, resumes: [], interviews: [], conversation: null };
      const jobDetail = { ...job, description: '（走查合成岗位）负责桌面应用的后端与采集链路。', welfare: ['五险一金', '弹性工作'], related, agent_assessment: null };
      // 替身记录直接挂在报告上（对象引用）：中途出错也能看到已发生的命中与错误
      const shim = { hits: {}, log: [], errors: [] };
      out.shim = shim;
      out.console_errors = consoleErrors;
      /** 路径名精确匹配（带查询串的请求只看路径）；值是响应信封里的 data（`/api/confirmations` 的 data 是 `{ items }`，与后端一致）。 */
      const bodies = {
        '/api/confirmations': { items: tickets },
        '/api/interviews/777': interviewDetail,
        '/api/interviews': [interview],
        '/api/jobs/filters/meta': { fields: {}, cities: [{ code: 101010100, name: '北京' }, { code: 101020100, name: '上海' }], source: 'fallback', fetched_at: null, cached: false, stale: false },
        '/api/jobs/4242/related': related,
        '/api/jobs/4242': jobDetail,
        '/api/jobs': { items: [job], next_cursor: null, total: 1 },
      };
      const syntheticSession = { id: 999, project_id: projectId, pi_session_id: 'verify-other-session', title: '面试所在会话（合成）', created_at: iso(-30 * 60_000), last_active_at: iso(-5 * 60_000), is_current: false };
      // 页面里的替身：会话列表在真实列表之后追加合成会话；抽屉读到会话详情（REST 读在服务端标记已读）之后不再有未读
      const shimScript = `(() => {
        if (window.__bossagentDevVerifyShim) return;
        const BODIES = ${JSON.stringify(bodies)};
        const SESSION = ${JSON.stringify(syntheticSession)};
        const UNREAD = ${JSON.stringify([{ job_id: 4242, unread_count: 2, last_message_at: iso(-60_000) }])};
        const record = { hits: {}, log: [], errors: [], conversationRead: false };
        window.__bossagentDevVerifyShim = record;
        const origin = new URL(location.href).origin;
        const original = window.fetch.bind(window);
        const json = (data) => new Response(JSON.stringify({ ok: true, data }), { status: 200, headers: { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' } });
        const hit = (method, url) => {
          const path = new URL(url, location.href).pathname;
          record.hits[path] = (record.hits[path] ?? 0) + 1;
          if (record.log.length < 80) record.log.push({ method, url: String(url).slice(0, 120) });
        };
        window.fetch = async (input, init) => {
          const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
          const method = String(init?.method ?? input?.method ?? 'GET').toUpperCase();
          let path = null;
          try {
            const target = new URL(url, location.href);
            if (target.origin !== origin) return original(input, init);
            path = target.pathname;
            if (method === 'GET' && path === '/api/sessions') {
              hit(method, url);
              const response = await original(input, init);
              const payload = response.ok ? await response.json() : null;
              return payload ? json({ ...payload.data, items: [...(payload.data?.items ?? []), SESSION] }) : response;
            }
            if (method === 'GET' && path === '/api/conversations/unread') {
              hit(method, url);
              return json(record.conversationRead ? [] : UNREAD);
            }
            if (method === 'GET' && path === '/api/jobs/4242/conversation') {
              hit(method, url);
              record.conversationRead = true;
              // 抽屉里的未读徽标只活到读到会话详情为止：延迟应答，走查才能先看到徽标再看到它清零
              await new Promise((resolveDelay) => setTimeout(resolveDelay, 2500));
              return json(null);
            }
            if (method === 'GET' && Object.hasOwn(BODIES, path)) {
              hit(method, url);
              return json(BODIES[path]);
            }
          } catch (error) {
            record.errors.push(String(path ?? url) + ': ' + String(error));
            throw error;
          }
          return original(input, init);
        };
      })();`;
      const debug = contents.debugger;
      const onDetach = (_event, reason) => shim.errors.push(`detached: ${reason}`);
      debug.on('detach', onDetach);
      debug.attach('1.3');
      // 新文档脚本由渲染进程的 Page agent 在已启用的会话里执行：不先 Page.enable，注册会成功但脚本永远不会运行
      await debug.sendCommand('Page.enable');
      await debug.sendCommand('Page.addScriptToEvaluateOnNewDocument', { source: shimScript });
      const reloaded = new Promise((resolveReload) => contents.once('did-finish-load', resolveReload));
      contents.reload();
      await reloaded;
      await sleep(1500);
      await installErrorListeners();
      // 重载后的消息走 GET /api/agent/messages（不经替身），对照实时路径：可见错误条目仍是每次失败提问一条（两次提问 → 2）；
      // Pi 的这个接口返回的是模型上下文投影，被自动重试替代的失败尝试不在里面，所以没有「已自动重试 N 次」这一行
      const reloadedErrorText = await lastErrorText();
      out.error_entry_after_reload = await waitFor(`(document.querySelector('main')?.innerText || '').includes(${JSON.stringify(reloadedErrorText)})`, 20_000);
      out.fold_notes_after_reload = squash(await mainText()).match(/已自动重试 \d+ 次[^ ]*/g) ?? [];
      out.error_entries_after_reload = await errorEntries(reloadedErrorText);
      out.error_bubbles_after_reload = await contents.executeJavaScript(`[...document.querySelectorAll('main')].flatMap((main) => [...main.querySelectorAll('*')].filter((el) => el.children.length === 0 && el.textContent.trim() === '出错了')).length`);
      out.failure_banner_after_reload = await failureBannerText();
      out.messages_after_reload = await errorMessages();
      await shoot('8b-after-reload');
      /** 把页面里的命中与日志收进报告（页面数组整体替换；`errors` 只留主进程这边调试器 detach 一种来源）。 */
      const collectShim = async () => {
        const page = await contents.executeJavaScript(
          '(() => { const r = window.__bossagentDevVerifyShim; return r ? { hits: r.hits, log: r.log, errors: r.errors, conversation_read: r.conversationRead } : null; })()',
        );
        if (!page) return;
        shim.hits = page.hits;
        shim.log = page.log;
        shim.page_errors = page.errors;
        shim.conversation_read = page.conversation_read;
      };
      // 渲染进程直接取一次票据，确认替身应答在页面里是正常的 200 JSON
      out.probe_confirmations = await contents.executeJavaScript(
        `fetch('/api/confirmations?project_id=${projectId}').then(async (r) => ({ status: r.status, type: r.headers.get('content-type'), body: (await r.text()).slice(0, 160) }), (e) => ({ error: String(e) }))`,
      );
      await collectShim();

      // ---- 确认卡片：7 张合成票据（5 待确认 / 1 已批准 / 1 已拒绝），只看不点 ----
      const CARD = 'main div.rounded-xl.border.p-4.shadow-sm';
      out.cards_shown = await waitFor(`document.querySelectorAll('${CARD}').length >= 7`, 20_000);
      out.card_texts = await contents.executeJavaScript(`[...document.querySelectorAll('${CARD}')].map((el) => el.innerText.replace(/\\s+/g, ' ').trim())`);
      out.card_buttons = await contents.executeJavaScript(`[...document.querySelectorAll('${CARD}')].map((el) => [...el.querySelectorAll('button')].map((button) => button.textContent.trim()))`);
      out.nav_on_chat = await navText();
      await shoot('9-cards');
      await scrollIntoView(CARD, 4);
      await shoot('9b-cards-platform-write');
      await scrollIntoView(CARD, 5);
      await shoot('9c-cards-approved-rejected');

      // ---- 岗位页：侧栏「对话」徽标、列表行「HR 新消息 ×2」、抽屉读到会话后清零 ----
      await clickNav('岗位');
      out.nav_on_jobs = await navText();
      out.jobs_unread_badge = await waitFor(`[...document.querySelectorAll('tbody tr')].some((el) => el.innerText.includes('HR 新消息 ×2'))`, 20_000);
      await shoot('10-jobs-unread');
      out.job_row_clicked = await contents.executeJavaScript(`(() => {
        const row = [...document.querySelectorAll('tbody tr')].find((el) => el.innerText.includes(${JSON.stringify(jobTitle)}));
        if (row) row.click();
        return Boolean(row);
      })()`);
      const drawerHeading = `([...document.querySelectorAll('aside h3')].find((el) => el.innerText.includes('与 HR 沟通'))?.innerText ?? '')`;
      out.drawer_unread_badge = await waitFor(`${drawerHeading}.includes('HR 新消息')`, 5000);
      // 替身对会话详情延迟应答：徽标此刻还在，先截图，再看它清零
      await shoot('10b-jobs-drawer-unread');
      out.drawer_badge_cleared = await waitFor(`Boolean(${drawerHeading}) && !${drawerHeading}.includes('HR 新消息')`, 10_000);
      out.row_badge_cleared = await waitFor(`![...document.querySelectorAll('tbody tr')].some((el) => el.innerText.includes('HR 新消息'))`, 10_000);
      out.drawer_conversation_text = squash(await contents.executeJavaScript(`(() => { const h = [...document.querySelectorAll('aside h3')].find((el) => el.innerText.includes('与 HR 沟通')); return h ? h.closest('section').innerText : ''; })()`));
      await shoot('11-jobs-drawer');
      await collectShim();

      // ---- 面试页：进行中的面试标「在别的会话中」并给「回到面试」；对话页：恢复横幅。两处都不点 ----
      await clickNav('面试');
      out.interviews_other_session = await waitFor(`(document.querySelector('main')?.innerText || '').includes('在别的会话中')`, 20_000);
      out.interviews_page_text = squash(await mainText());
      await shoot('12-interviews');
      await clickNav('对话');
      out.resume_banner_shown = await waitFor(`(document.querySelector('main')?.innerText || '').includes('另一场模拟面试还在进行')`, 20_000);
      out.resume_banner = await contents.executeJavaScript(`(() => {
        // 文档顺序里最后一个以标题开头的 div 就是标题本身，向上找横幅容器
        const title = [...document.querySelectorAll('main div')].filter((el) => el.innerText.trim().startsWith('另一场模拟面试还在进行')).pop();
        const banner = title?.closest('.rounded-lg');
        return banner ? { text: banner.innerText.replace(/\\s+/g, ' ').trim(), buttons: [...banner.querySelectorAll('button')].map((button) => ({ text: button.textContent.trim(), disabled: button.disabled })) } : null;
      })()`);
      out.card_job_link = await contents.executeJavaScript(`(() => { const link = document.querySelector('main button[title="打开岗位详情"]'); return link ? link.textContent.trim() : null; })()`);
      await shoot('13-resume-banner');

      await collectShim();
      out.renderer_errors = await contents.executeJavaScript('window.__verifyErrors');
      out.screenshots = shots;
      // 收尾这次是主动 detach，不算异常
      debug.removeListener('detach', onDetach);
      debug.detach();
    }
  } catch (error) {
    report.errors.push(String(error));
  }
  await mkdir(logDir, { recursive: true });
  await writeFile(join(logDir, 'dev-verify.json'), `${JSON.stringify(report, null, 2)}\n`);
  if (process.env.BOSSAGENT_DEV_VERIFY_QUIT === '1') app.quit();
}

// 关闭序列（ARCH §7.1、PRD §6.8、ADR-023）：POST /api/system/shutdown → Rust 自行停任务 / Pi / sidecar、等服务器排空并刷日志 → 超时则 taskkill 进程树。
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

// 验证钩子下不让 Chromium 把被其他窗口遮住的窗口判为不可见：否则被遮挡时不出新帧，走查截图会是过期画面或空白。
if (process.env.BOSSAGENT_DEV_VERIFY) app.commandLine.appendSwitch('disable-features', 'CalculateNativeWinOcclusion');

app.whenReady().then(async () => {
  if (!hasSingleInstanceLock) return;
  try {
    await loadSettings();
    await startBackend();
    attachRuntimeTokenInjection();
    attachContentSecurityPolicy();
    attachDownloadHandler();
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
