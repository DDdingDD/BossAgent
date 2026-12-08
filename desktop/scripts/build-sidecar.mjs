// 构建 Python sidecar（M6 阶段 C，ADR-023）：在仓库根建 .venv-sidecar/（已存在则复用；BOSSAGENT_SIDECAR_PYTHON 指定建环境用的
// python.exe，默认取 PATH 上的 python）→ 安装 crawler/requirements-build.txt → 用 PyInstaller 按 crawler/bossagent-worker.spec
// 冻结成 one-dir 的 crawler/dist/worker/（worker.exe + _internal/）→ 自检：worker.exe --self-test 与 --import-check（都必须通过），
// 再按 Rust 的环境白名单（PATH 里没有 Python）经真实管道发一条 ping（协议冒烟）。electron-builder 的 extraResources 把
// crawler/dist/worker 放进 <资源目录>/resources/crawler/，Rust 的 WorkerTarget::locate 优先命中 worker.exe；打包版因此不依赖本机 Python。
// 首次构建需要联网安装依赖。用法：npm run build:sidecar

import { spawn, spawnSync } from 'node:child_process';
import { existsSync, readdirSync, statSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..');
const isWindows = process.platform === 'win32';
const venv = join(root, '.venv-sidecar');
const venvPython = join(venv, isWindows ? 'Scripts' : 'bin', isWindows ? 'python.exe' : 'python');
const distDir = join(root, 'crawler', 'dist');
const workerExe = join(distDir, 'worker', isWindows ? 'worker.exe' : 'worker');
/** 与 Rust `agent::pi_proc::ENV_WHITELIST` 相同（`tasks::sidecar::sidecar_env` 用它过滤 sidecar 的环境）。 */
const ENV_WHITELIST = ['PATH', 'SystemRoot', 'TEMP', 'USERPROFILE', 'APPDATA', 'LOCALAPPDATA'];

function fail(message) {
  console.error(`[build-sidecar] ${message}`);
  process.exit(1);
}

function run(label, command, args, capture = false) {
  console.log(`[build-sidecar] ${label} …`);
  const result = spawnSync(command, args, { cwd: root, stdio: capture ? 'pipe' : 'inherit', encoding: capture ? 'utf8' : undefined });
  if (result.error) fail(`${label} 无法启动 ${command}：${result.error.message}`);
  if (result.status !== 0) {
    if (capture) {
      process.stdout.write(result.stdout ?? '');
      process.stderr.write(result.stderr ?? '');
    }
    fail(`${label} 失败（退出码 ${result.status ?? '?'}）`);
  }
  return `${result.stdout ?? ''}${result.stderr ?? ''}`.trim();
}

/** sidecar 的环境：只继承白名单键；Windows 下 PATH 换成只有 System32，证明冻结后的 worker.exe 不依赖本机 Python。 */
function sidecarEnv() {
  const env = {};
  for (const key of ENV_WHITELIST) {
    const actual = Object.keys(process.env).find((name) => name.toUpperCase() === key);
    if (actual !== undefined) env[key] = process.env[actual];
  }
  if (isWindows) env.PATH = `${env.SystemRoot}\\System32`;
  return env;
}

/** 协议冒烟：经真实 stdin / stdout 管道发一条 ping，收到应答后关闭 stdin（= Rust 要求退出），进程须以 0 退出。 */
function protocolSmoke() {
  return new Promise((resolveSmoke, reject) => {
    const child = spawn(workerExe, [], { env: sidecarEnv(), stdio: ['pipe', 'pipe', 'pipe'] });
    let stdout = '';
    let stderr = '';
    let answered = false;
    const timer = setTimeout(() => {
      child.kill();
      reject(new Error(`ping 10 s 内没有应答\n${stderr}`));
    }, 10_000);
    child.stdout.setEncoding('utf8');
    child.stderr.setEncoding('utf8');
    child.stderr.on('data', (chunk) => {
      stderr += chunk;
    });
    child.stdout.on('data', (chunk) => {
      stdout += chunk;
      // 应答一到就关闭 stdin：worker 随后自行退出
      if (!answered && stdout.includes('\n')) {
        answered = true;
        child.stdin.end();
      }
    });
    child.on('error', (error) => {
      clearTimeout(timer);
      reject(error);
    });
    child.on('close', (code) => {
      clearTimeout(timer);
      if (code === 0) resolveSmoke({ stdout, stderr });
      else reject(new Error(`worker.exe 退出码 ${code}\n${stderr}`));
    });
    child.stdin.write(`${JSON.stringify({ type: 'ping', id: 'smoke', env_keys: true })}\n`);
  });
}

function totalBytes(dir) {
  let bytes = 0;
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name);
    bytes += entry.isDirectory() ? totalBytes(path) : statSync(path).size;
  }
  return bytes;
}

async function main() {
  // 1. 构建环境
  if (!existsSync(venvPython)) {
    const base = process.env.BOSSAGENT_SIDECAR_PYTHON || 'python';
    run(`用 ${base} 创建 ${relative(root, venv)}`, base, ['-m', 'venv', venv]);
  }
  console.log(`[build-sidecar] ${run('查询 Python 版本', venvPython, ['--version'], true)}`);

  // 2. 依赖（已满足时 pip 不联网）
  run('安装 crawler/requirements-build.txt', venvPython, ['-m', 'pip', 'install', '-r', 'crawler/requirements-build.txt']);

  // 3. PyInstaller one-dir
  run('PyInstaller', venvPython, [
    '-m',
    'PyInstaller',
    '--noconfirm',
    '--clean',
    '--distpath',
    'crawler/dist',
    '--workpath',
    'crawler/build',
    'crawler/bossagent-worker.spec',
  ]);
  if (!existsSync(workerExe)) fail(`未找到 ${workerExe}`);

  // 4. 产物自检：golden 回放（不导入 DrissionPage）与 DrissionPage 真实导入各跑一次，输出里必须带成功标记
  for (const [flag, marker] of [
    ['--self-test', 'self-test ok'],
    ['--import-check', 'import-check ok'],
  ]) {
    const output = run(`worker ${flag}`, workerExe, [flag], true);
    if (!output.includes(marker)) {
      process.stdout.write(output);
      fail(`${flag} 的输出里没有「${marker}」`);
    }
    console.log(output);
  }

  // 5. 协议冒烟：没有 Python 的环境里经真实管道 ping 一次，并确认 DrissionPage 预导入没有失败
  const { stdout, stderr } = await protocolSmoke();
  const reply = JSON.parse(stdout.split('\n')[0]);
  if (reply.type !== 'done' || reply.id !== 'smoke' || reply.data?.pong !== true || typeof reply.data?.worker_version !== 'string') {
    fail(`ping 应答不符合协议：${stdout.split('\n')[0]}`);
  }
  if (!stderr.includes('ready (python')) fail(`stderr 里没有就绪行：\n${stderr}`);
  if (stderr.includes('preload failed')) fail(`DrissionPage 预导入失败：\n${stderr}`);
  console.log(`[build-sidecar] 协议冒烟通过：${stdout.split('\n')[0]}`);

  console.log(`[build-sidecar] ${workerExe}（目录 ${(totalBytes(join(distDir, 'worker')) / 1024 / 1024).toFixed(1)} MB）`);
}

main().catch((error) => fail(error.message));
