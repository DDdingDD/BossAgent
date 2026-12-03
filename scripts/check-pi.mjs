// 校验全局安装的 Pi 编码代理版本是否在支持范围内（ARCH §14.1 验证项 #9）。
// 用法：node scripts/check-pi.mjs
// 退出码：0 = 在范围内；1 = 未找到或版本不符。

import { execSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const pkg = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'));
const { package: piPackage, versionRange } = pkg.bossagent.pi;

function globalNodeModules() {
  // Windows: %APPDATA%\npm\node_modules；其他平台退回 `npm root -g`。
  if (process.env.APPDATA) {
    const dir = join(process.env.APPDATA, 'npm', 'node_modules');
    if (existsSync(dir)) return dir;
  }
  try {
    return execSync('npm root -g', { encoding: 'utf8' }).trim();
  } catch {
    return null;
  }
}

function rangeToRegExp(range) {
  // 仅支持 "1.6.x" 这类通配形式。
  const m = /^(\d+)\.(\d+)\.x$/.exec(range);
  if (!m) throw new Error(`unsupported versionRange: ${range}`);
  return new RegExp(`^${m[1]}\\.${m[2]}\\.\\d+$`);
}

const modules = globalNodeModules();
const manifest = modules && join(modules, piPackage, 'package.json');
if (!manifest || !existsSync(manifest)) {
  console.error(`[check-pi] 未找到全局 Pi 包 ${piPackage}（已查找 ${modules ?? '全局 node_modules'}）`);
  console.error('[check-pi] 请先安装：npm install -g @earendil-works/pi-coding-agent');
  process.exit(1);
}

const pi = JSON.parse(readFileSync(manifest, 'utf8'));
const version = pi.version ?? 'unknown';
const binRel = pi.bin?.pi;
if (!rangeToRegExp(versionRange).test(version)) {
  console.error(`[check-pi] Pi 版本 ${version} 不在支持范围 ${versionRange} 内`);
  process.exit(1);
}
if (!binRel) {
  console.error('[check-pi] Pi package.json 缺少 bin.pi');
  process.exit(1);
}

console.log(`[check-pi] ${piPackage} ${version} @ ${manifest}`);
console.log(`[check-pi] bin.pi = ${binRel}`);
