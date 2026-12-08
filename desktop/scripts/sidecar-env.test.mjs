import test from 'node:test';
import assert from 'node:assert/strict';
import { createSidecarEnv } from './sidecar-env.mjs';

test('Windows sidecar 环境按键名大小写不敏感继承并使用 System32', () => {
  const env = createSidecarEnv({
    path: 'C:\\Python311;C:\\other',
    systemroot: 'C:\\Windows',
    temp: 'C:\\Temp',
    userprofile: 'C:\\Users\\test',
    appdata: 'C:\\Users\\test\\AppData\\Roaming',
    localappdata: 'C:\\Users\\test\\AppData\\Local',
    BOSSAGENT_RUNTIME_TOKEN: 'must-not-leak',
    PYTHONPATH: 'must-not-leak',
  }, 'win32');
  assert.deepEqual(env, {
    PATH: 'C:\\Windows\\System32',
    SystemRoot: 'C:\\Windows',
    TEMP: 'C:\\Temp',
    USERPROFILE: 'C:\\Users\\test',
    APPDATA: 'C:\\Users\\test\\AppData\\Roaming',
    LOCALAPPDATA: 'C:\\Users\\test\\AppData\\Local',
  });
  assert.equal(Object.values(env).includes('must-not-leak'), false);
});

test('Windows 缺少或留空 SystemRoot 时明确失败，不生成 undefined PATH', () => {
  for (const source of [{ PATH: 'C:\\Python311' }, { SystemRoot: '   ', PATH: 'C:\\Python311' }]) {
    assert.throws(() => createSidecarEnv(source, 'win32'), /缺少 SystemRoot/);
  }
});

test('非 Windows 保留白名单 PATH，不重写为 System32', () => {
  assert.deepEqual(createSidecarEnv({ Path: '/usr/bin', HOME: '/home/test', OTHER: 'x' }, 'linux'), { PATH: '/usr/bin' });
});
