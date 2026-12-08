// 应用内 BOSS 登录：Cookie 值只在主进程内从独立临时 session 直送 loopback Rust，不进 renderer / 日志 / URL。
// 与 crawler/boss_crawler.py 的 LOGIN_URL、COOKIE_NAMES、COOKIE_DOMAIN_SUFFIX 保持一致。

export const LOGIN_URL = 'https://www.zhipin.com/web/user/?ka=header-login';
export const COOKIE_NAMES = ['wt2', '__zp_stoken__', 'bst'];

const COOKIE_POLL_MS = 1000;
const TASK_POLL_MS = 1000;
const RETRY_BASE_MS = 1000;
const RETRY_MAX_MS = 15_000;
const REQUEST_TIMEOUT_MS = 10_000;
const LOAD_TIMEOUT_MS = 30_000;
const SHUTDOWN_TIMEOUT_MS = 15_000;
const TERMINAL_STATUSES = new Set(['done', 'stopped', 'failed']);

async function withTimeout(promise, timeoutMs, message) {
  let timer;
  try {
    return await Promise.race([
      promise,
      new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Error(message)), timeoutMs);
      }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}

export function isBossDomain(domain) {
  if (typeof domain !== 'string') return false;
  const normalized = domain.trim().toLowerCase().replace(/^\.+/, '');
  return normalized === 'zhipin.com' || normalized.endsWith('.zhipin.com');
}

export function isAllowedBossUrl(value) {
  try {
    const url = new URL(value);
    return url.protocol === 'https:' && isBossDomain(url.hostname);
  } catch {
    return false;
  }
}

export function expirationToIso(expirationDate) {
  if (typeof expirationDate !== 'number' || !Number.isFinite(expirationDate) || expirationDate <= 0) return null;
  const date = new Date(expirationDate * 1000);
  return Number.isNaN(date.getTime()) ? null : date.toISOString();
}

export function toLoginCookies(cookies) {
  if (!Array.isArray(cookies)) return [];
  const items = [];
  for (const cookie of cookies) {
    if (!cookie || !COOKIE_NAMES.includes(cookie.name) || !isBossDomain(cookie.domain)) continue;
    if (typeof cookie.value !== 'string' || cookie.value.trim() === '') continue;
    items.push({
      name: cookie.name,
      value: cookie.value,
      domain: cookie.domain,
      expires_at: expirationToIso(cookie.expirationDate),
      ...(typeof cookie.path === 'string' ? { path: cookie.path } : {}),
      ...(typeof cookie.secure === 'boolean' ? { secure: cookie.secure } : {}),
      ...(typeof cookie.httpOnly === 'boolean' ? { http_only: cookie.httpOnly } : {}),
    });
  }
  return items;
}

function retryDelay(failures) {
  return Math.min(RETRY_MAX_MS, RETRY_BASE_MS * 2 ** Math.max(0, failures - 1));
}

export function createBossLogin({ BrowserWindow, session, backendUrl, runtimeToken, getMainWindow, fetchImpl = fetch, loadTimeoutMs = LOAD_TIMEOUT_MS, shutdownTimeoutMs = SHUTDOWN_TIMEOUT_MS }) {
  const active = new Map();
  let startPromise = null;
  let shuttingDown = false;
  let partitionSequence = 0;

  async function api(method, path, body, { timeoutMs = REQUEST_TIMEOUT_MS } = {}) {
    const response = await fetchImpl(`${backendUrl}${path}`, {
      method,
      headers: { 'X-BossAgent-Token': runtimeToken, 'Content-Type': 'application/json' },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: timeoutMs > 0 ? AbortSignal.timeout(timeoutMs) : undefined,
    });
    if (!response.ok) throw new Error(`BOSS 登录请求失败（HTTP ${response.status}）`);
    const text = await response.text();
    if (!text) return null;
    try {
      return JSON.parse(text);
    } catch {
      throw new Error('BOSS 登录接口返回了无效 JSON');
    }
  }

  function clearTimers(state) {
    clearTimeout(state.cookieTimer);
    clearTimeout(state.taskTimer);
    state.cookieTimer = null;
    state.taskTimer = null;
  }

  async function requestStop(state) {
    if (!state.stopPromise) {
      state.stopPromise = api('POST', `/api/tasks/${state.id}/stop`).catch(() => null);
    }
    return state.stopPromise;
  }

  function cleanup(state, { stop }) {
    if (state.cleanupPromise) return state.cleanupPromise;
    state.cleaning = true;
    clearTimers(state);
    state.cleanupPromise = (async () => {
      if (state.window && !state.window.isDestroyed()) state.window.destroy();
      if (stop) await requestStop(state);
      try {
        await state.session?.clearData();
      } catch {
        // 临时 session 随窗口销毁；清理失败不阻断应用退出。
      }
      if (active.get(state.id) === state) active.delete(state.id);
    })();
    return state.cleanupPromise;
  }

  function scheduleCookiePoll(state, delay = COOKIE_POLL_MS) {
    if (state.cleaning || state.cookiesSubmitted) return;
    state.cookieTimer = setTimeout(() => {
      state.cookieTimer = null;
      void pollCookies(state);
    }, delay);
  }

  async function pollCookies(state) {
    if (state.cleaning || state.cookiesSubmitted || state.cookiePolling) return;
    state.cookiePolling = true;
    let failures = state.cookieFailures;
    try {
      const raw = await state.session.cookies.get({});
      const cookies = toLoginCookies(raw);
      if (cookies.some((cookie) => cookie.name === 'wt2')) {
        await api('POST', `/api/tasks/login/${state.id}/cookies`, { project_id: state.projectId, cookies });
        state.cookiesSubmitted = true;
        failures = 0;
      } else {
        failures = 0;
      }
    } catch {
      failures += 1;
    } finally {
      state.cookieFailures = failures;
      state.cookiePolling = false;
    }
    scheduleCookiePoll(state, failures ? retryDelay(failures) : COOKIE_POLL_MS);
  }

  function scheduleTaskPoll(state, delay = TASK_POLL_MS) {
    if (state.cleaning) return;
    state.taskTimer = setTimeout(() => {
      state.taskTimer = null;
      void pollTask(state);
    }, delay);
  }

  async function pollTask(state) {
    if (state.cleaning || state.taskPolling) return;
    state.taskPolling = true;
    let terminal = false;
    let failures = state.taskFailures;
    try {
      const envelope = await api('GET', `/api/tasks/${state.id}`);
      terminal = TERMINAL_STATUSES.has(envelope?.data?.status);
      if (terminal) state.terminalStatus = envelope.data.status;
      failures = 0;
    } catch {
      failures += 1;
    } finally {
      state.taskFailures = failures;
      state.taskPolling = false;
    }
    if (terminal) {
      await cleanup(state, { stop: false });
      return;
    }
    scheduleTaskPoll(state, failures ? retryDelay(failures) : TASK_POLL_MS);
  }

  function denyNavigation(contents, eventName) {
    contents.on(eventName, (event, url) => {
      if (!isAllowedBossUrl(url)) event.preventDefault();
    });
  }

  function createLoginWindow(state, parent) {
    const loginSession = session.fromPartition(`boss-login-${state.id}-${Date.now()}-${partitionSequence += 1}`);
    loginSession.setPermissionRequestHandler((_contents, _permission, callback) => callback(false));
    loginSession.setPermissionCheckHandler(() => false);
    // 登录页只用于扫码与 Cookie 提交；独立临时 session 不继承 defaultSession 的下载策略，必须单独全部取消。
    loginSession.on('will-download', (event) => event.preventDefault());
    state.session = loginSession;
    state.window = new BrowserWindow({
      parent,
      modal: true,
      width: 1100,
      height: 800,
      show: false,
      title: '登录 BOSS 直聘',
      webPreferences: {
        session: loginSession,
        nodeIntegration: false,
        contextIsolation: true,
        sandbox: true,
        webSecurity: true,
      },
    });
    state.window.setMenuBarVisibility(false);
    state.window.webContents.setWindowOpenHandler(() => ({ action: 'deny' }));
    denyNavigation(state.window.webContents, 'will-navigate');
    denyNavigation(state.window.webContents, 'will-redirect');
    state.window.once('ready-to-show', () => {
      if (!state.cleaning && !state.window.isDestroyed()) state.window.show();
    });
    state.window.once('closed', () => {
      if (!state.cleaning) void cleanup(state, { stop: true });
    });
  }

  async function startInternal(projectId) {
    const parent = getMainWindow();
    if (!parent || parent.isDestroyed()) throw new Error('主窗口不可用，无法打开 BOSS 登录窗口');
    // 启动阶段的 CDP 预检可能超过普通请求超时。这里不主动 abort：fetch 中止不会取消 Rust，
    // 超时后丢失任务 ID 会让已接受的任务继续占用槽位。退出时由 shuttingDown 分支负责停止。
    const envelope = await api('POST', '/api/tasks/login/in-app', { project_id: projectId }, { timeoutMs: 0 });
    const id = envelope?.data?.id;
    if (!Number.isSafeInteger(id) || id <= 0) throw new Error('BOSS 登录接口未返回有效任务 ID');
    if (shuttingDown) {
      await api('POST', `/api/tasks/${id}/stop`).catch(() => null);
      throw new Error('应用正在退出');
    }
    if (parent.isDestroyed()) {
      await api('POST', `/api/tasks/${id}/stop`).catch(() => null);
      throw new Error('主窗口已关闭，无法打开 BOSS 登录窗口');
    }

    const state = {
      id,
      projectId,
      session: null,
      window: null,
      cookieTimer: null,
      taskTimer: null,
      cookiePolling: false,
      taskPolling: false,
      cookieFailures: 0,
      taskFailures: 0,
      terminalStatus: null,
      cookiesSubmitted: false,
      stopPromise: null,
      cleanupPromise: null,
      cleaning: false,
    };
    active.set(id, state);
    try {
      createLoginWindow(state, parent);
      // 页面加载与后端任务状态相互独立：即使 BOSS 导航 stalled，也能发现终态或执行退出清理。
      scheduleCookiePoll(state, 0);
      scheduleTaskPoll(state, 0);
      await withTimeout(state.window.loadURL(LOGIN_URL), loadTimeoutMs, 'BOSS 登录页加载超时');
    } catch {
      const completed = state.terminalStatus === 'done';
      await cleanup(state, { stop: !state.terminalStatus });
      if (!completed) throw new Error('无法打开 BOSS 直聘登录页');
    }
    return envelope.data;
  }

  function start(projectId) {
    if (!Number.isSafeInteger(projectId) || projectId <= 0) return Promise.reject(new Error('projectId 必须是正整数'));
    if (shuttingDown) return Promise.reject(new Error('应用正在退出'));
    if (startPromise || active.size > 0) return Promise.reject(new Error('已有 BOSS 登录任务正在进行'));
    const promise = startInternal(projectId).finally(() => {
      if (startPromise === promise) startPromise = null;
    });
    startPromise = promise;
    return promise;
  }

  async function shutdown() {
    if (shuttingDown) return;
    shuttingDown = true;
    // 不等待尚未返回任务 ID 的 start：后端退出流程会停止它；若响应先到达，startInternal 会按 shuttingDown 停止。
    // 所有清理仍有总上限，不能因导航或 session 清理 stalled 而阻断 stopBackend。
    const work = Promise.all([...active.values()].map((state) => cleanup(state, { stop: true })));
    await withTimeout(work, shutdownTimeoutMs, 'BOSS 登录清理超时').catch(() => null);
  }

  return { start, shutdown };
}
