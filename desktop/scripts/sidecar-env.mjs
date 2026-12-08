// 与 Rust agent::pi_proc::ENV_WHITELIST 相同：sidecar 只继承这些键，不继承 BossAgent 令牌或用户其他环境。
export const SIDECAR_ENV_WHITELIST = ['PATH', 'SystemRoot', 'TEMP', 'USERPROFILE', 'APPDATA', 'LOCALAPPDATA'];

/** Windows 的环境键不区分大小写；输出统一使用白名单里的规范拼写。 */
export function createSidecarEnv(source = process.env, platform = process.platform) {
  const env = {};
  const names = Object.keys(source);
  for (const key of SIDECAR_ENV_WHITELIST) {
    const actual = names.find((name) => name.toUpperCase() === key.toUpperCase());
    if (actual !== undefined && source[actual] !== undefined) env[key] = source[actual];
  }
  if (platform === 'win32') {
    if (typeof env.SystemRoot !== 'string' || env.SystemRoot.trim() === '') {
      throw new Error('Windows sidecar 冒烟环境缺少 SystemRoot');
    }
    // PATH 只保留 System32，证明冻结后的 worker.exe 不依赖本机 Python。
    env.PATH = `${env.SystemRoot}\\System32`;
  }
  return env;
}
