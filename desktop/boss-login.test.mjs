import test from 'node:test';
import assert from 'node:assert/strict';
import { createBossLogin, expirationToIso, isAllowedBossUrl, isBossDomain, LOGIN_URL, toLoginCookies } from './boss-login.mjs';

test('只允许 HTTPS 的 zhipin.com 及其子域导航', () => {
  for (const url of [LOGIN_URL, 'https://zhipin.com/', 'https://m.zhipin.com/login?from=test']) {
    assert.equal(isAllowedBossUrl(url), true, url);
  }
  for (const url of [
    'http://www.zhipin.com/web/user/',
    'https://evilzhipin.com/',
    'https://zhipin.com.evil/',
    'https://www.zhipin.com.evil/',
    'https://zhipin.com@evil.example/',
    'javascript:alert(1)',
    'not a url',
  ]) {
    assert.equal(isAllowedBossUrl(url), false, url);
  }
});

test('Cookie 域按完整 DNS 标签匹配', () => {
  for (const domain of ['zhipin.com', '.zhipin.com', 'www.zhipin.com', '.M.ZHIPIN.COM']) {
    assert.equal(isBossDomain(domain), true, domain);
  }
  for (const domain of ['evilzhipin.com', 'zhipin.com.evil', '.evilzhipin.com', '', null]) {
    assert.equal(isBossDomain(domain), false, String(domain));
  }
});

test('expirationDate 秒转 ISO，会话或非法到期时间为 null', () => {
  assert.equal(expirationToIso(1700000000), '2023-11-14T22:13:20.000Z');
  assert.equal(expirationToIso(1700000000.125), '2023-11-14T22:13:20.125Z');
  for (const value of [undefined, null, -1, 0, Number.NaN, Number.POSITIVE_INFINITY, '1700000000']) {
    assert.equal(expirationToIso(value), null);
  }
});

test('仅转换白名单 Cookie 字段并丢弃未知项、空值和非法域', () => {
  const converted = toLoginCookies([
    { name: 'wt2', value: 'secret-wt2', domain: '.zhipin.com', path: '/', expirationDate: 1700000000, httpOnly: true },
    { name: '__zp_stoken__', value: 'secret-token', domain: 'www.zhipin.com', path: '/', expirationDate: 1700000001.125 },
    { name: 'bst', value: 'secret-bst', domain: '.m.zhipin.com', expirationDate: -1 },
    { name: 'unknown', value: 'unknown-value', domain: '.zhipin.com', expirationDate: 1700000000 },
    { name: 'wt2', value: 'wrong-domain', domain: '.evilzhipin.com', expirationDate: 1700000000 },
    { name: 'bst', value: '', domain: '.zhipin.com', expirationDate: 1700000000 },
  ]);
  assert.deepEqual(converted, [
    { name: 'wt2', value: 'secret-wt2', domain: '.zhipin.com', expires_at: '2023-11-14T22:13:20.000Z', path: '/', http_only: true },
    { name: '__zp_stoken__', value: 'secret-token', domain: 'www.zhipin.com', expires_at: '2023-11-14T22:13:21.125Z', path: '/' },
    { name: 'bst', value: 'secret-bst', domain: '.m.zhipin.com', expires_at: null },
  ]);
  assert.equal(toLoginCookies(null).length, 0);
});

function loginHarness(fetchImpl, loadURL) {
  const listeners = new Map();
  const loginSession = {
    cookies: { get: async () => [] },
    setPermissionRequestHandler() {},
    setPermissionCheckHandler() {},
    on(name, callback) { listeners.set(name, callback); },
    clearData: async () => {},
  };
  class FakeWindow {
    constructor() {
      this.destroyed = false;
      this.listeners = new Map();
      this.webContents = { on() {}, setWindowOpenHandler() {} };
    }
    setMenuBarVisibility() {}
    once(name, callback) { this.listeners.set(name, callback); }
    isDestroyed() { return this.destroyed; }
    show() {}
    destroy() {
      this.destroyed = true;
      this.listeners.get('closed')?.();
    }
    loadURL(...args) { return loadURL(...args); }
  }
  const login = createBossLogin({
    BrowserWindow: FakeWindow,
    session: { fromPartition: () => loginSession },
    backendUrl: 'http://127.0.0.1:1',
    runtimeToken: 'test-runtime-token',
    getMainWindow: () => ({ isDestroyed: () => false }),
    fetchImpl,
    loadTimeoutMs: 30,
    shutdownTimeoutMs: 30,
  });
  return { login, listeners };
}

function jsonResponse(data) {
  return new Response(JSON.stringify(data), { status: 200, headers: { 'Content-Type': 'application/json' } });
}

test('启动请求不使用普通 10 秒中止信号，避免丢失已接受任务 ID', async () => {
  let startSignal;
  const { login } = loginHarness(async (url, options) => {
    if (url.endsWith('/api/tasks/login/in-app')) {
      startSignal = options.signal;
      return jsonResponse({ data: { id: 1, status: 'running' } });
    }
    if (url.endsWith('/api/tasks/1')) return jsonResponse({ data: { id: 1, status: 'done' } });
    throw new Error(`unexpected request: ${url}`);
  }, async () => {});
  const task = await login.start(1);
  assert.equal(task.id, 1);
  assert.equal(startSignal, undefined);
  await login.shutdown();
});

test('登录临时 session 注册并取消所有下载', async () => {
  const { login, listeners } = loginHarness(async (url) => {
    if (url.endsWith('/api/tasks/login/in-app')) return jsonResponse({ data: { id: 3, status: 'running' } });
    if (url.endsWith('/api/tasks/3')) return jsonResponse({ data: { id: 3, status: 'done' } });
    throw new Error(`unexpected request: ${url}`);
  }, async () => {});
  await login.start(1);
  const onDownload = listeners.get('will-download');
  assert.equal(typeof onDownload, 'function');
  let prevented = false;
  onDownload({ preventDefault() { prevented = true; } }, { getURL: () => 'https://www.zhipin.com/file' });
  assert.equal(prevented, true);
  await login.shutdown();
});

test('BOSS 导航卡死仍轮询任务，超时会停止任务且退出不被阻塞', async () => {
  const requests = [];
  const { login } = loginHarness(async (url) => {
    requests.push(url);
    if (url.endsWith('/api/tasks/login/in-app')) return jsonResponse({ data: { id: 7, status: 'running' } });
    if (url.endsWith('/api/tasks/7')) return jsonResponse({ data: { id: 7, status: 'running' } });
    if (url.endsWith('/api/tasks/7/stop')) return jsonResponse({ data: { stopping: true } });
    throw new Error(`unexpected request: ${url}`);
  }, () => new Promise(() => {}));
  const starting = login.start(1);
  await new Promise((resolve) => setTimeout(resolve, 5));
  await login.shutdown();
  assert.ok(requests.some((url) => url.endsWith('/api/tasks/7')), '加载未完成也必须轮询任务');
  assert.ok(requests.some((url) => url.endsWith('/api/tasks/7/stop')), '退出必须停止已登记任务');
  await assert.rejects(starting, /无法打开 BOSS 直聘登录页/);
});
