import { describe, expect, it } from 'vitest';
import en from '../../i18n/locales/en.json';
import zhCN from '../../i18n/locales/zh-CN.json';
import type { EnvReport, EnvToolReport, EnvWorkerReport } from '../../types';
import { ENV_ROW_LABEL_KEYS, envRows, sidecarBundled, sidecarFileName } from './envRows';

/** 文案键原样返回：断言用到的是哪个键。 */
const t = (key: string): string => key;

const ok = (version: string, path?: string): EnvToolReport => ({ found: true, version, path });

function report(python: EnvToolReport, worker: EnvWorkerReport, rest: Partial<EnvReport> = {}): EnvReport {
  return {
    checked_at: '2026-12-08T00:00:00Z',
    node: ok('v24.12.0', 'C:\\nodejs\\node.exe'),
    pi: ok('1.6.1', 'C:\\Users\\a\\AppData\\Roaming\\npm\\node_modules\\@earendil-works\\pi-coding-agent'),
    python,
    worker,
    chrome: ok('131.0.6778.205', 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe'),
    chromedriver: ok('131.0.6778.205'),
    all_ok: false,
    ...rest,
  };
}

const bundled: EnvWorkerReport = { found: true, kind: 'exe', path: 'C:\\app\\resources\\crawler\\worker.exe' };
const script: EnvWorkerReport = { found: true, kind: 'script', path: 'C:\\git\\BossAgent\\crawler\\worker.py' };
const lost: EnvWorkerReport = { found: false, kind: null, hint: '未找到采集 sidecar（worker.exe / worker.py），请重新安装 BossAgent' };
const pythonMissing: EnvToolReport = { found: false, hint: '未找到 python，请安装 Python ≥ 3.10' };

function lookup(tree: unknown, key: string): unknown {
  return key.split('.').reduce<unknown>((node, part) => (node as Record<string, unknown> | undefined)?.[part], tree);
}

describe('envRows', () => {
  it('lists node, Pi, the sidecar, Python, Chrome and ChromeDriver in that order with label keys', () => {
    const rows = envRows(report(ok('3.14.3', 'C:\\Python314\\python.exe'), script), t);
    expect(rows.map((row) => row.key)).toEqual(['node', 'pi', 'worker', 'python', 'chrome', 'chromedriver']);
    expect(rows.map((row) => ENV_ROW_LABEL_KEYS[row.key])).toEqual([
      'settings.envNode',
      'settings.envPi',
      'settings.envWorker',
      'settings.envPython',
      'settings.envChrome',
      'settings.envChromedriver',
    ]);
  });

  it('shows a tool row as its version and path, and moves a hint next to the path', () => {
    const [node] = envRows(report(ok('3.14.3'), script), t);
    expect(node).toEqual({ key: 'node', state: 'ok', mark: 'v24.12.0', text: 'C:\\nodejs\\node.exe', title: 'C:\\nodejs\\node.exe', hint: null });
    // 找到了但带指引（版本过低 / 大版本不一致）：仍显示版本与路径，指引另起一行
    const driver = ok('130.0.6723.70', 'C:\\home\\driver\\chromedriver.exe');
    const [, , , , , chromedriver] = envRows(report(ok('3.14.3'), script, { chromedriver: { ...driver, hint: 'ChromeDriver 130.0.6723.70 与 Chrome 大版本 131 不一致' } }), t);
    expect(chromedriver).toEqual({ key: 'chromedriver', state: 'bad', mark: '130.0.6723.70', text: 'C:\\home\\driver\\chromedriver.exe', title: 'C:\\home\\driver\\chromedriver.exe', hint: 'ChromeDriver 130.0.6723.70 与 Chrome 大版本 131 不一致' });
  });

  it('marks a bundled sidecar and says that Python is not needed, even when Python is missing', () => {
    const rows = envRows(report(pythonMissing, bundled), t);
    expect(rows[2]).toEqual({ key: 'worker', state: 'ok', mark: '✓', text: 'settings.envWorkerBundled', title: 'C:\\app\\resources\\crawler\\worker.exe', hint: null });
    expect(rows[3]).toEqual({ key: 'python', state: 'skip', mark: '—', text: 'settings.envPythonNotNeeded', title: null, hint: null });
    // 本机恰好装了 Python：同样显示「不需要」，不报版本
    expect(envRows(report(ok('3.9.0', 'C:\\Python39\\python.exe'), bundled), t)[3]).toEqual(rows[3]);
  });

  it('keeps Python a required row while the sidecar is the worker.py script', () => {
    const rows = envRows(report(pythonMissing, script), t);
    expect(rows[2]).toEqual({ key: 'worker', state: 'ok', mark: '✓', text: 'settings.envWorkerScript', title: 'C:\\git\\BossAgent\\crawler\\worker.py', hint: null });
    expect(rows[3]).toEqual({ key: 'python', state: 'bad', mark: '✗', text: '未找到 python，请安装 Python ≥ 3.10', title: null, hint: null });
    expect(envRows(report(ok('3.14.3', 'C:\\Python314\\python.exe'), script), t)[3]).toEqual({ key: 'python', state: 'ok', mark: '3.14.3', text: 'C:\\Python314\\python.exe', title: 'C:\\Python314\\python.exe', hint: null });
  });

  it('shows the backend hint when no sidecar can be found', () => {
    expect(envRows(report(ok('3.14.3'), lost), t)[2]).toEqual({ key: 'worker', state: 'bad', mark: '✗', text: lost.hint, title: null, hint: null });
  });

  it('treats a report without the worker field (older backend) as the script form', () => {
    const older = { ...report(pythonMissing, bundled), worker: undefined } as unknown as EnvReport;
    expect(sidecarBundled(older)).toBe(false);
    const rows = envRows(older, t);
    expect(rows[2]).toMatchObject({ key: 'worker', state: 'bad', mark: '✗', text: '' });
    expect(rows[3]).toMatchObject({ key: 'python', state: 'bad', mark: '✗', text: '未找到 python，请安装 Python ≥ 3.10' });
  });

  it('reports every row as missing before the report arrives', () => {
    const rows = envRows(null, t);
    expect(rows).toHaveLength(6);
    expect(rows.every((row) => row.state === 'bad' && row.mark === '✗' && row.text === '' && row.title === null && row.hint === null)).toBe(true);
  });

  it('has a bad row exactly when the backend says the environment is not ok', () => {
    const good = ok('3.14.3');
    const cases: [EnvReport, boolean][] = [
      [report(good, bundled, { all_ok: true }), true],
      [report(pythonMissing, bundled, { all_ok: true }), true],
      [report(good, script, { all_ok: true }), true],
      [report(pythonMissing, script), false],
      [report(good, lost), false],
      [report(good, bundled, { node: { found: true, version: 'v18.20.5', hint: 'Node 版本过低，需要 ≥ 22.19' } }), false],
      [report(good, bundled, { chrome: { found: false, hint: '未找到 Chrome' } }), false],
    ];
    for (const [env, allOk] of cases) {
      expect(env.all_ok, JSON.stringify(env.worker)).toBe(allOk);
      expect(envRows(env, t).some((row) => row.state === 'bad'), JSON.stringify(env.worker)).toBe(!allOk);
    }
  });

  it('names the sidecar file for the diagnostics table', () => {
    expect(sidecarFileName('exe')).toBe('worker.exe');
    expect(sidecarFileName('script')).toBe('worker.py');
    expect(sidecarFileName(null)).toBe('-');
    expect(sidecarFileName(undefined)).toBe('-');
  });

  it('uses keys that exist in both locales', () => {
    for (const key of [...Object.values(ENV_ROW_LABEL_KEYS), 'settings.envWorkerBundled', 'settings.envWorkerScript', 'settings.envPythonNotNeeded']) {
      for (const locale of [zhCN, en]) {
        const text = lookup(locale, key);
        expect(typeof text === 'string' && text.trim() !== '', `${key} in ${locale === en ? 'en' : 'zh-CN'}`).toBe(true);
      }
    }
  });
});
