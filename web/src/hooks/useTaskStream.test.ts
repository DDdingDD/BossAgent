import { describe, expect, it } from 'vitest';
import { applyBreakerEvent, fetchAllLogPages, initialState, mergeLines, parseTaskEnvelope, planSnapshot, prepareSnapshot, reducer } from './useTaskStream';
import type { LogLine, TaskView, WriteAttemptView } from '../types';

function view(id: number, status: TaskView['status'], collected = 0): TaskView {
  return {
    id,
    project_id: 1,
    project_name: 'AI 算法',
    kind: 'collection',
    status,
    params: { keywords: ['Rust'], cities: ['上海'], limits: { max_jobs: 100 } },
    progress: { keyword_index: 1, keyword_total: 2, city_index: 1, city_total: 1, collected, added: collected, inserted: collected, updated: 0, rejected: 0, scrolls: 3 },
    stats: null,
    error_code: null,
    error_message: null,
    log_path: null,
    started_at: '2026-12-04T10:00:00+08:00',
    finished_at: null,
  };
}

const line = (n: number): LogLine => ({ n, ts: '2026-12-04T10:00:00+08:00', level: 'info', message: `line ${n}` });

describe('task stream snapshot precedence', () => {
  it('ignores replayed updates already covered by the snapshot', () => {
    let state = reducer(initialState, { type: 'snapshot', payload: { current: view(7, 'running', 40), latest_seq: 10, login_state: null } });
    expect(state.lastSeq).toBe(10);
    expect(state.task?.id).toBe(7);

    // 重连补偿回放的旧进度
    state = reducer(state, { type: 'taskUpdate', view: view(7, 'running', 5), seq: 9 });
    expect(state.task?.progress.collected).toBe(40);
    expect(state.lastSeq).toBe(10);

    // 快照之后的新事件照常应用
    state = reducer(state, { type: 'taskUpdate', view: view(7, 'done', 60), seq: 11 });
    expect(state.task?.status).toBe('done');
    expect(state.lastSeq).toBe(11);
  });

  it('keeps a non-terminal task on an idle snapshot until its final view arrives', () => {
    let state = reducer(initialState, { type: 'taskUpdate', view: view(7, 'running'), seq: 3 });
    state = reducer(state, { type: 'snapshot', payload: { current: null, latest_seq: 12, login_state: null } });
    expect(state.task?.status).toBe('running');
    expect(state.lastSeq).toBe(12);

    state = reducer(state, { type: 'taskView', view: { ...view(7, 'stopped'), finished_at: '2026-12-04T10:01:00+08:00' } });
    expect(state.task?.status).toBe('stopped');
  });

  it('replaces the displayed task with the snapshot current and restarts its lines', () => {
    let state = reducer(initialState, { type: 'taskUpdate', view: view(7, 'running'), seq: 3 });
    state = reducer(state, { type: 'log', taskId: 7, line: line(1) });
    state = reducer(state, { type: 'snapshot', payload: { current: view(8, 'running'), latest_seq: 20, login_state: null } });
    expect(state.task?.id).toBe(8);
    expect(state.lines).toEqual([]);
  });

  it('keeps the login state of another project out of the snapshot', () => {
    const loginState = { project_id: 2, status: 'available', account_id: 1, account_bound: true, cookie_expires_at: null, cookie_in_memory: true, can_collect: true, message: '', browser: null };
    let state = reducer(initialState, { type: 'loginState', value: { ...loginState, project_id: 1 } });
    state = reducer(state, { type: 'snapshot', payload: { current: null, latest_seq: 1, login_state: loginState }, loginState: undefined });
    expect(state.loginState?.project_id).toBe(1);
    state = reducer(state, { type: 'snapshot', payload: { current: null, latest_seq: 2, login_state: loginState }, loginState });
    expect(state.loginState?.project_id).toBe(2);
  });
});

describe('task log merge', () => {
  it('deduplicates replayed lines by n and appends new ones in order', () => {
    let state = reducer(initialState, { type: 'taskUpdate', view: view(7, 'running'), seq: 1 });
    state = reducer(state, { type: 'log', taskId: 7, line: line(1) });
    state = reducer(state, { type: 'log', taskId: 7, line: line(2) });
    // 重连补偿：2 已见过，3 是缺口
    state = reducer(state, { type: 'lines', taskId: 7, lines: [line(2), line(3)] });
    expect(state.lines.map((l) => l.n)).toEqual([1, 2, 3]);
    // 实时流随后重放 3，再送 4
    state = reducer(state, { type: 'log', taskId: 7, line: line(3) });
    state = reducer(state, { type: 'log', taskId: 7, line: line(4) });
    expect(state.lines.map((l) => l.n)).toEqual([1, 2, 3, 4]);
  });

  it('ignores lines of another task and clears lines when the task changes', () => {
    let state = reducer(initialState, { type: 'taskUpdate', view: view(7, 'running'), seq: 1 });
    state = reducer(state, { type: 'log', taskId: 7, line: line(1) });
    // 上一任务的日志在断线期间回放
    state = reducer(state, { type: 'log', taskId: 6, line: line(9) });
    state = reducer(state, { type: 'lines', taskId: 6, lines: [line(8)] });
    expect(state.lines.map((l) => l.n)).toEqual([1]);
    state = reducer(state, { type: 'taskUpdate', view: view(8, 'running'), seq: 2 });
    expect(state.lines).toEqual([]);
  });

  it('caps the buffer at the newest lines', () => {
    const all = Array.from({ length: 2500 }, (_, i) => line(i + 1));
    const merged = mergeLines([], all);
    expect(merged.length).toBe(2000);
    expect(merged[0].n).toBe(501);
    expect(mergeLines([line(1)], [])).toEqual([line(1)]);
  });
});

describe('lagged snapshot → resync', () => {
  it('plans a resync from the seq before the snapshot and keeps lines of the same task', () => {
    const plan = planSnapshot(view(7, 'running'), [line(1), line(2)], { current: view(7, 'running', 40), latest_seq: 30, login_state: null, lagged: 12, hint: 'resync' }, 18);
    expect(plan).toEqual({ loadLogsFor: null, refreshTask: null, resyncSince: 18 });
    const state = reducer(initialState, { type: 'snapshot', payload: { current: view(7, 'running', 40), latest_seq: 30, login_state: null, lagged: 12, hint: 'resync' } });
    expect(state.lastSeq).toBe(30);
    expect(state.task?.progress.collected).toBe(40);
  });

  it('does not plan a resync for a plain snapshot', () => {
    const plan = planSnapshot(null, [], { current: view(7, 'running'), latest_seq: 4, login_state: null }, 0);
    expect(plan).toEqual({ loadLogsFor: 7, refreshTask: null, resyncSince: null });
  });

  it('loads history for a task first seen in the snapshot', () => {
    expect(planSnapshot(view(7, 'done'), [line(1)], { current: view(8, 'running'), latest_seq: 9, login_state: null }, 5).loadLogsFor).toBe(8);
    // 同一任务但本地还没有任何行（刷新页面后首次快照）
    expect(planSnapshot(view(7, 'running'), [], { current: view(7, 'running'), latest_seq: 9, login_state: null }, 5).loadLogsFor).toBe(7);
    // 同一任务且已有行：缺口交给事件补偿
    expect(planSnapshot(view(7, 'running'), [line(1)], { current: view(7, 'running'), latest_seq: 9, login_state: null }, 5).loadLogsFor).toBeNull();
  });

  it('reads the authoritative view when the snapshot is idle but the local task is not terminal', () => {
    expect(planSnapshot(view(7, 'stopping'), [line(1)], { current: null, latest_seq: 9, login_state: null }, 5).refreshTask).toBe(7);
    expect(planSnapshot(view(7, 'failed'), [], { current: null, latest_seq: 9, login_state: null }, 5).refreshTask).toBeNull();
    expect(planSnapshot(null, [], { current: null, latest_seq: 9, login_state: null }, 5)).toEqual({ loadLogsFor: null, refreshTask: null, resyncSince: null });
  });
});

describe('connection snapshot baseline', () => {
  it('uses the old seq for a lagged resync before advancing to the snapshot', () => {
    const payload = { current: view(7, 'running', 40), latest_seq: 30, login_state: null, lagged: 12, hint: 'resync' };
    const prepared = prepareSnapshot(view(7, 'running', 20), [line(1)], payload, 18);
    expect(prepared).toEqual({ loadLogsFor: null, refreshTask: null, resyncSince: 18, reset: false, lastSeq: 30 });
  });

  it('keeps ordinary and REST snapshots monotonic even when their seq is lower', () => {
    const payload = { current: view(7, 'running', 40), latest_seq: 4, login_state: null };
    expect(prepareSnapshot(view(7, 'running'), [line(1)], payload, 20)).toMatchObject({ reset: false, lastSeq: 20 });

    let state = reducer(initialState, { type: 'taskUpdate', view: view(7, 'running'), seq: 20 });
    state = reducer(state, { type: 'log', taskId: 7, line: line(1) });
    state = reducer(state, { type: 'snapshot', payload, reset: false });
    expect(state.lastSeq).toBe(20);
    expect(state.lines).toEqual([line(1)]);
  });

  it('resets only a new connection first snapshot and discards the old backend task and logs', () => {
    const payload = { current: view(2, 'running'), latest_seq: 4, login_state: null };
    const prepared = prepareSnapshot(view(7, 'running'), [line(1)], payload, 20, true);
    expect(prepared).toEqual({ loadLogsFor: 2, refreshTask: null, resyncSince: null, reset: true, lastSeq: 4 });

    let state = reducer(initialState, { type: 'taskUpdate', view: view(7, 'running'), seq: 20 });
    state = reducer(state, { type: 'log', taskId: 7, line: line(1) });
    state = reducer(state, { type: 'snapshot', payload, reset: prepared.reset });
    expect(state).toMatchObject({ lastSeq: 4, lines: [] });
    expect(state.task?.id).toBe(2);

    const idle = { current: null, latest_seq: 1, login_state: null };
    state = reducer(state, { type: 'snapshot', payload: idle, reset: true });
    expect(state.task).toBeNull();
    expect(state.lastSeq).toBe(1);
  });

  it('does not clear same-backend state on the first snapshot', () => {
    const payload = { current: view(7, 'running', 40), latest_seq: 30, login_state: null };
    const prepared = prepareSnapshot(view(7, 'running', 20), [line(1)], payload, 20, true);
    expect(prepared.reset).toBe(false);
    expect(prepared.lastSeq).toBe(30);
    expect(prepared.loadLogsFor).toBeNull();
  });
});

describe('paged task logs', () => {
  it('follows next_since until eof and returns every page', async () => {
    const requested: number[] = [];
    const pages = [
      { task_id: 7, lines: [line(1), line(2)], next_since: 2, eof: false },
      { task_id: 7, lines: [line(3), line(4)], next_since: 4, eof: false },
      { task_id: 7, lines: [line(5)], next_since: 5, eof: true },
    ];
    const lines = await fetchAllLogPages(async (since) => {
      requested.push(since);
      return pages[requested.length - 1];
    });
    expect(requested).toEqual([0, 2, 4]);
    expect(lines.map((entry) => entry.n)).toEqual([1, 2, 3, 4, 5]);
  });

  it('stops on a non-advancing cursor instead of looping forever', async () => {
    let calls = 0;
    const lines = await fetchAllLogPages(async (since) => {
      calls += 1;
      return { task_id: 7, lines: [line(1)], next_since: since, eof: false };
    });
    expect(calls).toBe(1);
    expect(lines.map((entry) => entry.n)).toEqual([1]);
  });

  it('stops requesting and returns no lines when its connection becomes stale', async () => {
    let active = true;
    const requested: number[] = [];
    const lines = await fetchAllLogPages(
      async (since) => {
        requested.push(since);
        active = false;
        return { task_id: 7, lines: [line(1)], next_since: 1, eof: false };
      },
      0,
      () => active,
    );
    expect(requested).toEqual([0]);
    expect(lines).toEqual([]);
  });
});

describe('dismiss and REST view guards', () => {
  it('dismisses only terminal tasks', () => {
    let state = reducer(initialState, { type: 'taskUpdate', view: view(7, 'running'), seq: 1 });
    state = reducer(state, { type: 'dismiss' });
    expect(state.task?.id).toBe(7);
    state = reducer(state, { type: 'taskUpdate', view: view(7, 'done'), seq: 2 });
    state = reducer(state, { type: 'dismiss' });
    expect(state.task).toBeNull();
    expect(state.lines).toEqual([]);
  });

  it('does not let a REST view revert a terminal or more advanced status', () => {
    let state = reducer(initialState, { type: 'taskUpdate', view: view(7, 'done'), seq: 5 });
    state = reducer(state, { type: 'taskView', view: view(7, 'running') });
    expect(state.task?.status).toBe('done');

    state = reducer(state, { type: 'taskUpdate', view: view(8, 'stopping'), seq: 6 });
    state = reducer(state, { type: 'taskView', view: view(8, 'running') });
    expect(state.task?.status).toBe('stopping');
    state = reducer(state, { type: 'taskView', view: view(8, 'stopped') });
    expect(state.task?.status).toBe('stopped');
    // 别的任务的视图不影响当前任务
    state = reducer(state, { type: 'taskView', view: view(9, 'failed') });
    expect(state.task?.id).toBe(8);
  });
});

describe('parseTaskEnvelope', () => {
  it('drops frames without a numeric seq (pong)', () => {
    expect(parseTaskEnvelope('{"kind":"pong","ts":"2026-12-04T10:00:00+08:00"}')).toBeNull();
    expect(parseTaskEnvelope('not json')).toBeNull();
    expect(parseTaskEnvelope(42)).toBeNull();
    const env = parseTaskEnvelope('{"seq":3,"task_id":7,"project_id":1,"kind":"task.log","status":"running","ts":"t","payload":{"n":1,"ts":"t","level":"info","message":"ok"}}');
    expect(env).toMatchObject({ seq: 3, kind: 'task.log', task_id: 7 });
  });
});

describe('platform write mirror (M4)', () => {
  const closed = { open: false, reason: null, tripped_at: null };
  const attempt = (id: number | null, status: WriteAttemptView['status']): WriteAttemptView => ({
    id,
    project_id: 1,
    job_id: 10,
    job_title: '后端开发',
    company: '字节跳动',
    action: 'send_greeting',
    channel: 'page',
    status,
    result: null,
    attempt_point: null,
    error_code: null,
    reserved_at: '2026-12-06T10:00:00+08:00',
    attempted_at: null,
    finished_at: null,
  });

  it('takes the breaker and the in-flight attempt from the snapshot', () => {
    const tripped = { open: true, reason: 'publish_rejected:37', tripped_at: '2026-12-06T10:00:00+08:00' };
    let state = reducer(initialState, {
      type: 'snapshot',
      payload: { current: null, latest_seq: 5, login_state: null, breaker: { send: tripped, page_write: closed }, active_attempt: attempt(null, 'reserved') },
      breaker: { send: tripped, page_write: closed },
      activeAttempt: attempt(null, 'reserved'),
    });
    expect(state.breaker).toEqual({ send: tripped, page_write: closed });
    expect(state.activeAttempt?.status).toBe('reserved');

    // 快照没有在途尝试 → 监督横幅消失；熔断镜像以服务端为准
    state = reducer(state, { type: 'snapshot', payload: { current: null, latest_seq: 6, login_state: null }, breaker: { send: closed, page_write: closed }, activeAttempt: null });
    expect(state.activeAttempt).toBeNull();
    expect(state.breaker).toEqual({ send: closed, page_write: closed });
  });

  it('keeps the mirror when a REST-calibrated snapshot omits the fields', () => {
    const breaker = { send: closed, page_write: { open: true, reason: 'verify_page', tripped_at: '2026-12-06T10:00:00+08:00' } };
    let state = reducer(initialState, { type: 'snapshot', payload: { current: null, latest_seq: 5, login_state: null }, breaker });
    state = reducer(state, { type: 'attemptUpdate', view: attempt(3, 'attempted'), seq: 6 });
    state = reducer(state, { type: 'snapshot', payload: { current: null, latest_seq: 6, login_state: null } });
    expect(state.breaker).toEqual(breaker);
    expect(state.activeAttempt?.id).toBe(3);
  });

  it('tracks attempt.update by seq and ignores replays already covered by the snapshot', () => {
    let state = reducer(initialState, { type: 'snapshot', payload: { current: null, latest_seq: 10, login_state: null }, activeAttempt: attempt(3, 'completed') });
    state = reducer(state, { type: 'attemptUpdate', view: attempt(3, 'attempted'), seq: 9 });
    expect(state.activeAttempt?.status).toBe('completed');
    state = reducer(state, { type: 'attemptUpdate', view: attempt(4, 'attempted'), seq: 11 });
    expect(state.activeAttempt).toEqual(attempt(4, 'attempted'));
    expect(state.lastSeq).toBe(11);
  });

  it('merges breaker.tripped / breaker.reset into the mirror and ignores malformed scopes', () => {
    expect(applyBreakerEvent(null, 'breaker.tripped', { scope: 'send', reason: 'account_mismatch', tripped_at: 't1' })).toEqual({
      send: { open: true, reason: 'account_mismatch', tripped_at: 't1' },
      page_write: closed,
    });
    let state = reducer(initialState, { type: 'breakerEvent', kind: 'breaker.tripped', payload: { scope: 'page_write', reason: 'verify_page', tripped_at: 't2' } });
    expect(state.breaker).toEqual({ send: closed, page_write: { open: true, reason: 'verify_page', tripped_at: 't2' } });
    // scope 非法：镜像原样保留
    state = reducer(state, { type: 'breakerEvent', kind: 'breaker.tripped', payload: { scope: 'carrier-pigeon', reason: 'x' } });
    expect(state.breaker?.page_write.open).toBe(true);
    state = reducer(state, { type: 'breakerEvent', kind: 'breaker.reset', payload: { scope: 'page_write', was_open: true } });
    expect(state.breaker).toEqual({ send: closed, page_write: closed });
  });
});
