import { describe, expect, it } from 'vitest';
import { readyFailureReason, waitForReady, type TranslateFn } from './ready';
import type { PiSnapshot, PiStatus } from '../types';

const translate: TranslateFn = (key, options) => (options?.detail ? `${key}:${String(options.detail)}` : key);

/** 按调用顺序返回给定状态；用完后重复最后一个。 */
const states = (...statuses: PiStatus[]) => {
  let calls = 0;
  const visited: PiStatus[] = [];
  const state = async () => {
    const status = statuses[Math.min(calls, statuses.length - 1)];
    calls += 1;
    visited.push(status);
    return { status } as PiSnapshot;
  };
  return { state, visited };
};

describe('waitForReady', () => {
  it('resolves immediately when Pi is ready', async () => {
    const { state, visited } = states('ready');
    expect(await waitForReady({ translate, state, intervalMs: 0 })).toEqual({ ok: true });
    expect(visited).toEqual(['ready']);
  });

  it('keeps polling through waitable statuses until ready', async () => {
    const { state, visited } = states('spawning', 'streaming', 'ready');
    expect(await waitForReady({ translate, state, attempts: 5, intervalMs: 0 })).toEqual({ ok: true });
    expect(visited).toEqual(['spawning', 'streaming', 'ready']);
  });

  it('stops on the first non-waitable status with its label', async () => {
    for (const status of ['idle', 'no_model', 'crashed'] as PiStatus[]) {
      const { state, visited } = states(status, 'ready');
      expect(await waitForReady({ translate, state, intervalMs: 0 })).toEqual({ ok: false, reason: 'unavailable', detail: `status.${status}` });
      expect(visited).toEqual([status]);
    }
  });

  it('times out after the configured number of attempts', async () => {
    const { state, visited } = states('spawning');
    expect(await waitForReady({ translate, state, attempts: 3, intervalMs: 0 })).toEqual({ ok: false, reason: 'timeout' });
    expect(visited).toEqual(['spawning', 'spawning', 'spawning']);
  });

  it('treats a failing state request as unavailable without retrying', async () => {
    let calls = 0;
    const state = async () => {
      calls += 1;
      throw new Error('boom');
    };
    expect(await waitForReady({ translate, state, intervalMs: 0 })).toEqual({ ok: false, reason: 'unavailable', detail: 'boom' });
    expect(calls).toBe(1);
  });
});

describe('readyFailureReason', () => {
  it('names the timeout and the unavailable detail', () => {
    expect(readyFailureReason({ ok: false, reason: 'timeout' }, translate)).toBe('chat.readyWaitTimeout');
    expect(readyFailureReason({ ok: false, reason: 'unavailable', detail: '未配置模型' }, translate)).toBe('chat.readyWaitUnavailable:未配置模型');
    expect(readyFailureReason({ ok: false, reason: 'unavailable' }, translate)).toBe('chat.readyWaitUnavailable:chat.placeholderNotReady');
  });
});
