// 打进 app.asar 的主进程文件（desktop/package.json 的 build.files）必须自洽。
// main.mjs 只在 dev 下跑得到验证：漏打包一个被引用的模块时，dev 一切正常，只有启动打包版才会看到
// 「A JavaScript error occurred in the main process」（M6 阶段 C 打包验收实测：阶段 A 新增的 download-policy.mjs 没进点名清单）。
// 这里断言：build.files 用通配符收全 desktop/ 顶层的 *.mjs / *.cjs（测试文件除外），且这些模块的相对引用都落在同一批文件里。

import test from 'node:test';
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const pkg = JSON.parse(readFileSync(join(here, 'package.json'), 'utf8'));

/** 顶层的非测试模块：应当全部随包。 */
const isModule = (name) => /\.(mjs|cjs)$/.test(name) && !/\.test\.(mjs|cjs)$/.test(name);
const modules = readdirSync(here).filter((entry) => isModule(entry));

test('build.files 用通配符收全顶层的非测试模块', () => {
  assert.ok(modules.includes('main.mjs') && modules.includes('preload.cjs'), modules.join(', '));
  for (const pattern of ['*.mjs', '*.cjs', '!*.test.mjs']) assert.ok(pkg.build.files.includes(pattern), `build.files 缺少 ${pattern}`);
  // 通配符之外逐个点名的只有 package.json：点名式清单正是漏打包的来源
  const named = pkg.build.files.filter((pattern) => !pattern.startsWith('*') && !pattern.startsWith('!'));
  assert.deepEqual(named, ['package.json']);
});

test('主进程模块的相对引用都指向随包的文件', () => {
  assert.ok(modules.length >= 3, modules.join(', '));
  for (const name of modules) {
    const source = readFileSync(join(here, name), 'utf8');
    for (const match of source.matchAll(/(?:from\s+|import\s*\(\s*|require\s*\(\s*)['"](\.{1,2}\/[^'"]+)['"]/g)) {
      const target = match[1];
      assert.ok(!target.startsWith('../'), `${name} 引用了 desktop/ 之外的 ${target}`);
      assert.ok(modules.includes(target.replace(/^\.\//, '')), `${name} 引用的 ${target} 不在 build.files 的匹配范围内`);
    }
  }
});
