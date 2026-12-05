import { describe, expect, it } from 'vitest';
import type { ChromedriverHealth, PageProbeReport, PageProbeStep } from '../types';
import { PROBE_FLOWS, failedStepCount, probeBody, probeStepLine, probeStepStatus, probeSummary, skippedReason } from './probe';

function step(over: Partial<PageProbeStep>): PageProbeStep {
  return { step: 'page_guard', ok: true, ms: 5, ...over };
}

const idleDriver: ChromedriverHealth = { running: false, pid: null, port: null, version: null, owned: false };

function report(steps: PageProbeStep[]): PageProbeReport {
  return {
    flow: 'greet',
    project_id: 1,
    job_id: 12,
    job_title: 'Rust 开发',
    company: '示例科技',
    city: '上海',
    steps,
    ok: steps.every((item) => item.ok),
    clicks: 1,
    open_detail: true,
    started_at: '2026-12-06T02:00:00Z',
    finished_at: '2026-12-06T02:00:03Z',
    chromedriver: { ...idleDriver, running: true, pid: 4242, port: 9515, version: '130.0.6723.70', owned: true },
  };
}

describe('probeBody', () => {
  it('rejects blank / non-integer / non-positive job ids', () => {
    expect(probeBody('', 'greet', true, '')).toBeNull();
    expect(probeBody('  ', 'greet', true, '')).toBeNull();
    expect(probeBody('1.5', 'greet', true, '')).toBeNull();
    expect(probeBody('0', 'greet', true, '')).toBeNull();
    expect(probeBody('-3', 'greet', true, '')).toBeNull();
    expect(probeBody('abc', 'greet', true, '')).toBeNull();
  });

  it('keeps open_detail only for the greet flow and omits blank / invalid city codes', () => {
    expect(PROBE_FLOWS).toEqual(['greet', 'message', 'exchange']);
    expect(probeBody(' 12 ', 'greet', true, '')).toEqual({ job_id: 12, flow: 'greet', open_detail: true });
    expect(probeBody('12', 'greet', false, '101020100')).toEqual({
      job_id: 12,
      flow: 'greet',
      open_detail: false,
      city_code: 101020100,
    });
    // 聊天页不点岗位卡片：open_detail 恒为 false，不随勾选变化
    expect(probeBody('12', 'message', true, '')).toEqual({ job_id: 12, flow: 'message', open_detail: false });
    expect(probeBody('12', 'exchange', true, 'abc')).toEqual({ job_id: 12, flow: 'exchange', open_detail: false });
    expect(probeBody('12', 'exchange', true, '0')).toEqual({ job_id: 12, flow: 'exchange', open_detail: false });
  });
});

describe('probe step summary', () => {
  it('distinguishes passed, skipped and failed steps', () => {
    expect(probeStepStatus(step({ step: 'page_guard' }))).toBe('✓ 5 ms');
    const skipped = step({ data: { skipped: true, reason: 'disabled' } });
    expect(skippedReason(skipped)).toBe('disabled');
    expect(probeStepStatus(skipped)).toBe('– disabled');
    expect(probeStepStatus(step({ data: { skipped: true } }))).toBe('– skipped');
    // skipped 不是 true，或 data 里根本没有 skipped：都不算跳过
    expect(skippedReason(step({ data: { skipped: false } }))).toBeNull();
    expect(skippedReason(step({}))).toBeNull();
    expect(probeStepStatus(step({ ok: false, error: 'LOGIN_REQUIRED：请先登录' }))).toBe('✗ LOGIN_REQUIRED：请先登录');
    expect(probeStepStatus(step({ ok: false }))).toBe('✗');
    expect(probeStepLine(step({ step: 'wait_for_card' }))).toBe('wait_for_card ✓ 5 ms');
  });

  it('summarizes the report and counts failed steps only', () => {
    const failed = step({ step: 'wait_for_card', ok: false, error: 'PLATFORM_UNAVAILABLE：节点未找到', ms: 0 });
    const skipped = step({ step: 'open_detail', data: { skipped: true, reason: 'disabled' }, ms: 0 });
    const value = report([step({ step: 'page_guard' }), failed, skipped]);
    expect(value.ok).toBe(false);
    expect(failedStepCount(value)).toBe(1);
    expect(failedStepCount(report([step({ step: 'page_guard' })]))).toBe(0);
    expect(probeSummary(value)).toBe(
      [
        'greet #12 示例科技 · Rust 开发 · 上海 · failed · clicks=1 · open_detail=true',
        'page_guard ✓ 5 ms',
        'wait_for_card ✗ PLATFORM_UNAVAILABLE：节点未找到',
        'open_detail – disabled',
      ].join('\n'),
    );
  });
});
