// Pi 就绪等待（对话页的确认通知与简历页的解析触发共用）：
// 只在 Pi 明确 Ready 后才允许发 prompt；超时、异常与不可恢复状态都必须阻断。
// 轮询次数 / 间隔 / 快照读取 / 文案函数都可注入，Vitest 在 node 环境直接测。

import { api, errorMessage } from '../api';
import type { PiSnapshot, PiStatus } from '../types';

/** 轮询期间可以继续等待的状态；其余（idle / ready / no_model / crashed）都立即得出结论。 */
export const WAITABLE_STATUSES: PiStatus[] = ['spawning', 'streaming', 'stopping', 'switching'];

export type ReadyWaitFailure = { ok: false; reason: 'timeout' | 'unavailable'; detail?: string };
export type ReadyWaitResult = { ok: true } | ReadyWaitFailure;

export type TranslateFn = (key: string, options?: Record<string, unknown>) => string;

export interface ReadyWaitOptions {
  translate: TranslateFn;
  /** 读取 Pi 快照；默认 `api.agent.state()`。 */
  state?: () => Promise<PiSnapshot>;
  /** 最多轮询次数，默认 20。 */
  attempts?: number;
  /** 轮询间隔（毫秒），默认 300。 */
  intervalMs?: number;
}

export const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/**
 * 轮询直到 Pi `ready`。非等待态直接返回 `unavailable`（带状态文案）；读快照失败同样返回 `unavailable`；
 * 轮询次数用尽返回 `timeout`。
 */
export async function waitForReady(options: ReadyWaitOptions): Promise<ReadyWaitResult> {
  const state = options.state ?? api.agent.state;
  const attempts = options.attempts ?? 20;
  const intervalMs = options.intervalMs ?? 300;
  for (let i = 0; i < attempts; i += 1) {
    try {
      const snap = await state();
      if (snap.status === 'ready') return { ok: true };
      if (!WAITABLE_STATUSES.includes(snap.status)) {
        return { ok: false, reason: 'unavailable', detail: options.translate(`status.${snap.status}`) };
      }
    } catch (e) {
      return { ok: false, reason: 'unavailable', detail: errorMessage(e) };
    }
    await sleep(intervalMs);
  }
  return { ok: false, reason: 'timeout' };
}

/** 失败原因文案：超时 / 不可用（带状态或错误详情）。 */
export function readyFailureReason(result: ReadyWaitFailure, translate: TranslateFn): string {
  return result.reason === 'timeout'
    ? translate('chat.readyWaitTimeout')
    : translate('chat.readyWaitUnavailable', { detail: result.detail ?? translate('chat.placeholderNotReady') });
}
