// 「Pi 与环境」检测表的行（M6 阶段 C，PRD F-09-01）：把环境检测报告整理成只含展示数据的行，组件只负责渲染。纯函数，不发请求。
// 采集 sidecar 随包（`worker.exe`）时用不到本机 Python：Python 一行显示「不需要」——与后端 `all_ok` 不计 Python 是同一条规则。
// 行里只有路径、版本和本地化文案键，不含任何敏感信息。

import type { EnvReport, EnvToolReport, EnvWorkerReport } from '../../types';

export type EnvRowKey = 'node' | 'pi' | 'worker' | 'python' | 'chrome' | 'chromedriver';

/** `ok` 正常；`bad` 缺失或需要处理（有 `bad` 行 ⇔ 后端 `all_ok=false`）；`skip` 当前形态下用不到。 */
export type EnvRowState = 'ok' | 'bad' | 'skip';

export interface EnvRow {
  key: EnvRowKey;
  state: EnvRowState;
  /** 状态列：版本号，或 ✓ / ✗ / —。 */
  mark: string;
  /** 说明列：路径，或本地化说明。 */
  text: string;
  /** 说明列是路径时用它作悬停提示（表格里会被截断）；说明类文案没有。 */
  title: string | null;
  /** 需要处理时的指引；说明列已经是路径时另起显示。 */
  hint: string | null;
}

/** 各行名称的文案键。 */
export const ENV_ROW_LABEL_KEYS: Readonly<Record<EnvRowKey, string>> = {
  node: 'settings.envNode',
  pi: 'settings.envPi',
  worker: 'settings.envWorker',
  python: 'settings.envPython',
  chrome: 'settings.envChrome',
  chromedriver: 'settings.envChromedriver',
};

export type Translate = (key: string) => string;

/** 采集 sidecar 随包（`worker.exe`）时不需要本机 Python；没有报告（尚未取得）时按脚本形态处理。 */
export function sidecarBundled(report: EnvReport | null): boolean {
  return report?.worker?.kind === 'exe';
}

/** 诊断表里用的文件名：随包 `worker.exe` · 脚本 `worker.py` · 没有为 `-`。 */
export function sidecarFileName(kind: 'exe' | 'script' | null | undefined): string {
  if (kind === 'exe') return 'worker.exe';
  if (kind === 'script') return 'worker.py';
  return '-';
}

function toolRow(key: Exclude<EnvRowKey, 'worker'>, tool: EnvToolReport | undefined): EnvRow {
  const current: EnvToolReport = tool ?? { found: false };
  return {
    key,
    // 找到了但带指引（版本过低、大版本不一致）同样需要处理
    state: current.found && !current.hint ? 'ok' : 'bad',
    mark: current.found ? (current.version ?? '✓') : '✗',
    text: current.path ?? current.hint ?? '',
    title: current.path ?? null,
    hint: current.path && current.hint ? current.hint : null,
  };
}

function workerRow(worker: EnvWorkerReport | undefined, t: Translate): EnvRow {
  if (worker?.found && worker.kind) {
    return {
      key: 'worker',
      state: 'ok',
      mark: '✓',
      text: t(worker.kind === 'exe' ? 'settings.envWorkerBundled' : 'settings.envWorkerScript'),
      title: worker.path ?? null,
      hint: null,
    };
  }
  return { key: 'worker', state: 'bad', mark: '✗', text: worker?.hint ?? '', title: null, hint: null };
}

/** 检测表的行：Node · Pi · 采集 sidecar · Python · Chrome · ChromeDriver。报告尚未取得（null）时各行都是「未找到」。 */
export function envRows(report: EnvReport | null, t: Translate): EnvRow[] {
  const python: EnvRow = sidecarBundled(report)
    ? { key: 'python', state: 'skip', mark: '—', text: t('settings.envPythonNotNeeded'), title: null, hint: null }
    : toolRow('python', report?.python);
  return [toolRow('node', report?.node), toolRow('pi', report?.pi), workerRow(report?.worker, t), python, toolRow('chrome', report?.chrome), toolRow('chromedriver', report?.chromedriver)];
}
