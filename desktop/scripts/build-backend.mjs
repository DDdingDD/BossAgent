// 构建 Rust 后端（release）：产出 backend/target/release/bossagent-backend(.exe)，供 electron-builder extraResources 使用。
// 用法：npm run build:backend

import { spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..');
const backendDir = join(root, 'backend');
const exe = join(backendDir, 'target', 'release', process.platform === 'win32' ? 'bossagent-backend.exe' : 'bossagent-backend');

console.log('[build-backend] cargo build --release …');
const result = spawnSync('cargo', ['build', '--release', '--manifest-path', join(backendDir, 'Cargo.toml')], { stdio: 'inherit' });
if (result.status !== 0) process.exit(result.status ?? 1);
if (!existsSync(exe)) {
  console.error(`[build-backend] 未找到 ${exe}`);
  process.exit(1);
}
console.log(`[build-backend] ${exe}`);
