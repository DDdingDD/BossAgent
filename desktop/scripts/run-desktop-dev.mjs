// 开发启动（ARCH §5.8、§14.1 "dev 模式注入验证"）：cargo build → 选端口 → Vite dev server（代理 /api、/ws）→ Electron。
//
// Electron 在 dev 下同样 spawn Rust（带 BOSSAGENT_DEV=1 与 Vite 端口，Origin 白名单追加 Vite 源），
// 令牌由 Electron 的 webRequest 注入到经 Vite 代理的请求上——与打包版同一条路径，只是渲染进程来源不同。
//
// 用法：npm run dev（在 desktop/ 或仓库根）；环境变量 BOSSAGENT_HOME / BOSSAGENT_VITE_PORT 可覆盖。

import { spawn, spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { createRequire } from 'node:module';
import { createServer as createNetServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer as createViteServer } from 'vite';

const require = createRequire(import.meta.url);
// Node 环境下 `electron` 模块导出可执行文件路径
const electronPath = require('electron');
const desktopDir = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const root = resolve(desktopDir, '..');
const backendDir = join(root, 'backend');
const webDir = join(root, 'web');

function findFreePort() {
  return new Promise((resolvePort, reject) => {
    const server = createNetServer();
    server.unref();
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const port = server.address().port;
      server.close((error) => (error ? reject(error) : resolvePort(port)));
    });
  });
}

function cargoBuild() {
  const result = spawnSync('cargo', ['build', '--manifest-path', join(backendDir, 'Cargo.toml')], { stdio: 'inherit' });
  if (result.status !== 0) process.exit(result.status ?? 1);
}

function exeName() {
  return process.platform === 'win32' ? 'bossagent-backend.exe' : 'bossagent-backend';
}

function killTree(child) {
  if (!child || child.exitCode !== null) return;
  if (process.platform === 'win32') {
    // Ctrl+C 下硬结束 Electron 及其子进程树（Rust / Pi），避免后端成为孤儿
    spawnSync('taskkill', ['/pid', String(child.pid), '/t', '/f'], { stdio: 'ignore' });
  } else {
    child.kill('SIGTERM');
  }
}

let electron = null;
let vite = null;
let exiting = false;

async function shutdown(code) {
  if (exiting) return;
  exiting = true;
  if (vite) await vite.close().catch(() => {});
  process.exit(code);
}

async function main() {
  if (!electronPath || typeof electronPath !== 'string') {
    throw new Error('未找到 electron 可执行文件：请先在 desktop/ 下执行 npm install');
  }
  if (!existsSync(webDir)) {
    throw new Error(`未找到前端项目 ${webDir}（web/ 尚未创建）`);
  }
  console.log('[dev] cargo build (debug) …');
  cargoBuild();
  const backendBin = join(backendDir, 'target', 'debug', exeName());
  if (!existsSync(backendBin)) throw new Error(`cargo build 后未找到 ${backendBin}`);

  const backendPort = Number(process.env.BOSSAGENT_BACKEND_PORT) || (await findFreePort());
  const vitePort = Number(process.env.BOSSAGENT_VITE_PORT) || (await findFreePort());
  const backendUrl = `http://127.0.0.1:${backendPort}`;

  // Vite dev server：渲染进程来源 http://localhost:<vitePort>；/api 与 /ws 代理到 Rust（changeOrigin 改写 Host）
  vite = await createViteServer({
    root: webDir,
    server: {
      host: 'localhost',
      port: vitePort,
      strictPort: true,
      proxy: {
        '/api': { target: backendUrl, changeOrigin: true },
        '/ws': { target: backendUrl, changeOrigin: true, ws: true },
      },
    },
  });
  await vite.listen();
  console.log(`[dev] vite   http://localhost:${vitePort}`);
  console.log(`[dev] backend ${backendUrl} (spawned by Electron)`);

  const env = { ...process.env };
  delete env.ELECTRON_RUN_AS_NODE; // 从 VS Code 等终端启动时可能被设置，否则 Electron 会以 Node 方式运行
  Object.assign(env, {
    BOSSAGENT_DEV: '1',
    BOSSAGENT_VITE_PORT: String(vitePort),
    BOSSAGENT_BACKEND_PORT: String(backendPort),
    BOSSAGENT_BACKEND_BIN: backendBin,
  });
  electron = spawn(electronPath, ['.'], { cwd: desktopDir, env, stdio: 'inherit' });
  electron.once('exit', (code) => shutdown(code ?? 0));
  electron.once('error', (error) => {
    console.error('[dev] electron 启动失败：', error.message);
    shutdown(1);
  });
}

process.on('SIGINT', () => {
  killTree(electron);
  shutdown(130);
});
process.on('SIGTERM', () => {
  killTree(electron);
  shutdown(143);
});

main().catch((error) => {
  console.error(`[dev] ${error instanceof Error ? error.message : String(error)}`);
  shutdown(1);
});
