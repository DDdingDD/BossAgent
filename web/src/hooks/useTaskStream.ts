// `/ws/tasks` 任务事件流（ARCH §9.3、ADR-019）：全局通道，不随方向切换关闭（AC-02-10）。
// - 连接 → 快照 `{current, latest_seq, login_state}` → `task.update`（payload = TaskView）与 `task.log`（LogLine）。
// - 记录全局 last_seq；重连或快照带 `hint=resync` 时用 `GET /api/tasks/events?since=` 补偿：
//   回放的 `task.update` 只补还没见过的 seq（快照优先），日志行按 `n` 去重合并；
//   `events_complete=false` 则改用 `current` + `logs` 接口校准，不假装事件完整。
// - 快照里是运行中的任务而本地还没有它的日志（刷新页面 / 断线期间换了任务）→ 先拉一次 `logs?since=0`。
// - 空闲快照但本地任务未终结 → 终态事件已丢失，按 id 读权威视图。
// - 登录态随快照与任务终态刷新；只接受与当前方向一致（或尚未选方向）的视图。

import { useCallback, useEffect, useReducer, useRef, useState } from 'react';
import { api, errorMessage } from '../api';
import type {
  LogLine,
  LoginStateView,
  TaskEnvelope,
  TaskSnapshot,
  TaskStatus,
  TaskView,
} from '../types';
import { isRecord, safeJsonParse } from '../util';
import type { ConnectionState } from './useAgentStream';

/** 日志环形缓冲上限（与 Rust `TaskLogs::RING_CAP` 一致）。 */
export const MAX_LINES = 2000;

export interface TaskStreamState {
  /** 面板显示的任务：运行中的，或本次会话看到过、尚未关闭的终态任务。 */
  task: TaskView | null;
  loginState: LoginStateView | null;
  lines: LogLine[];
  /** 全局任务事件 seq（不与 Agent seq 混用）。 */
  lastSeq: number;
  connection: ConnectionState;
}

export type TaskAction =
  | { type: 'connection'; value: ConnectionState }
  /** `loginState` 省略表示保留现有视图（快照里的视图属于别的方向）。 */
  | { type: 'snapshot'; payload: TaskSnapshot; loginState?: LoginStateView | null }
  | { type: 'taskUpdate'; view: TaskView; seq: number }
  /** REST 读到的视图（`GET /tasks/:id`、stop 响应）：没有 seq，只用于校准同一任务且不回退状态。 */
  | { type: 'taskView'; view: TaskView }
  | { type: 'log'; taskId: number; line: LogLine }
  | { type: 'lines'; taskId: number; lines: LogLine[] }
  | { type: 'loginState'; value: LoginStateView | null }
  | { type: 'seq'; seq: number }
  | { type: 'dismiss' };

export const initialState: TaskStreamState = {
  task: null,
  loginState: null,
  lines: [],
  lastSeq: 0,
  connection: 'connecting',
};

const STATUS_RANK: Record<string, number> = { queued: 0, running: 1, stopping: 2, stopped: 3, done: 3, failed: 3 };

export function isTerminal(status: TaskStatus | undefined): boolean {
  return status === 'stopped' || status === 'done' || status === 'failed';
}

/** 按行号去重合并（重连补偿会重放已收到的日志）；超过上限只保留最新的行。 */
export function mergeLines(existing: LogLine[], incoming: LogLine[], max = MAX_LINES): LogLine[] {
  if (incoming.length === 0) return existing;
  const seen = new Set(existing.map((line) => line.n));
  const merged = [...existing];
  for (const line of incoming) {
    if (seen.has(line.n)) continue;
    seen.add(line.n);
    merged.push(line);
  }
  merged.sort((a, b) => a.n - b.n);
  return merged.length > max ? merged.slice(merged.length - max) : merged;
}

function maxLineNo(lines: LogLine[]): number {
  return lines.length ? lines[lines.length - 1].n : 0;
}

export interface SnapshotFollowUp {
  /** 需要从头拉日志的任务（首次看到 / 本地没有它的行）。 */
  loadLogsFor: number | null;
  /** 快照已空闲但本地任务未终结：按 id 读权威视图。 */
  refreshTask: number | null;
  /** 快照带 `hint=resync` / `lagged`：需补偿 `since`（应用快照前的 last_seq）之后的事件。 */
  resyncSince: number | null;
}

/** 快照到达后的补偿决策（纯函数，便于测试）；`since` 为应用快照前的全局 last_seq。 */
export function planSnapshot(task: TaskView | null, lines: LogLine[], payload: TaskSnapshot, since: number): SnapshotFollowUp {
  const resync = payload.hint === 'resync' || typeof payload.lagged === 'number';
  if (payload.current) {
    const current = payload.current;
    return {
      loadLogsFor: task?.id !== current.id || lines.length === 0 ? current.id : null,
      refreshTask: null,
      resyncSince: resync ? since : null,
    };
  }
  return { loadLogsFor: null, refreshTask: task && !isTerminal(task.status) ? task.id : null, resyncSince: resync ? since : null };
}

function withTask(state: TaskStreamState, task: TaskView): TaskStreamState {
  // 换了任务 → 日志重新开始；同一任务保留已收到的行
  return { ...state, task, lines: state.task?.id === task.id ? state.lines : [] };
}

export function reducer(state: TaskStreamState, action: TaskAction): TaskStreamState {
  switch (action.type) {
    case 'connection':
      return { ...state, connection: action.value };
    case 'snapshot': {
      const { current, latest_seq } = action.payload;
      // 空闲快照：本地任务若仍未终结，保留它等待按 id 校准（终态事件在断线期间丢失）
      const task = current ?? state.task;
      return {
        ...(task ? withTask(state, task) : state),
        loginState: action.loginState === undefined ? state.loginState : action.loginState,
        lastSeq: Math.max(state.lastSeq, latest_seq),
      };
    }
    case 'taskUpdate': {
      // 快照或更新的实时事件已覆盖它（REST 补偿与实时流交错）
      if (action.seq <= state.lastSeq) return state;
      return withTask({ ...state, lastSeq: action.seq }, action.view);
    }
    case 'taskView': {
      const current = state.task;
      if (!current || current.id !== action.view.id) return state;
      // 终态是最终的；运行中的任务也不被较旧的 REST 视图回退
      if (isTerminal(current.status) || (STATUS_RANK[action.view.status] ?? 0) < (STATUS_RANK[current.status] ?? 0)) return state;
      return withTask(state, action.view);
    }
    case 'log':
      // 只收当前显示任务的日志；补偿回放的行按 n 去重
      if (state.task?.id !== action.taskId) return state;
      return { ...state, lines: mergeLines(state.lines, [action.line]) };
    case 'lines': {
      if (state.task?.id !== action.taskId) return state;
      return { ...state, lines: mergeLines(state.lines, action.lines) };
    }
    case 'loginState':
      return { ...state, loginState: action.value };
    case 'seq':
      return action.seq > state.lastSeq ? { ...state, lastSeq: action.seq } : state;
    case 'dismiss':
      // 只允许关闭终态任务；运行中的任务保持可见
      return state.task && isTerminal(state.task.status) ? { ...state, task: null, lines: [] } : state;
    default:
      return state;
  }
}

/** `pong` 等无 seq 帧忽略。 */
export function parseTaskEnvelope(data: unknown): TaskEnvelope | null {
  if (typeof data !== 'string') return null;
  const parsed = safeJsonParse(data);
  if (!isRecord(parsed) || typeof parsed.kind !== 'string' || typeof parsed.seq !== 'number') return null;
  return parsed as unknown as TaskEnvelope;
}

export function useTaskStream(projectId: number | null) {
  const [state, dispatch] = useReducer(reducer, initialState);
  const [stopping, setStopping] = useState(false);
  const stateRef = useRef(state);
  stateRef.current = state;
  const projectIdRef = useRef(projectId);
  projectIdRef.current = projectId;
  const lastSeqRef = useRef(0);
  const everConnectedRef = useRef(false);
  const generationRef = useRef(0);
  const stoppingRef = useRef(false);
  const resyncRef = useRef<(since: number) => Promise<void>>(async () => {});

  const loadLogs = useCallback(async (taskId: number, since: number) => {
    const generation = generationRef.current;
    try {
      const result = await api.tasks.logs(taskId, since);
      if (generation === generationRef.current) dispatch({ type: 'lines', taskId, lines: result.lines });
    } catch {
      // 日志暂不可读：保留已有行，下次补偿再试
    }
  }, []);

  const refreshTask = useCallback(async (taskId: number) => {
    const generation = generationRef.current;
    try {
      const view = await api.tasks.get(taskId);
      if (generation === generationRef.current) dispatch({ type: 'taskView', view });
    } catch {
      // 任务记录不可读：保留现有视图
    }
  }, []);

  const applySnapshot = useCallback(
    (payload: TaskSnapshot) => {
      const since = lastSeqRef.current;
      lastSeqRef.current = Math.max(since, payload.latest_seq);
      const loginState = payload.login_state;
      const mine = loginState !== null && (projectIdRef.current === null || loginState.project_id === projectIdRef.current);
      dispatch({ type: 'snapshot', payload, loginState: mine ? loginState : undefined });
      const plan = planSnapshot(stateRef.current.task, stateRef.current.lines, payload, since);
      if (plan.loadLogsFor !== null) void loadLogs(plan.loadLogsFor, 0);
      if (plan.refreshTask !== null) void refreshTask(plan.refreshTask);
      // 服务端订阅方落后 → 补偿 since 之后的事件
      if (plan.resyncSince !== null) void resyncRef.current(plan.resyncSince);
    },
    [loadLogs, refreshTask],
  );

  const applyEnvelope = useCallback(
    (env: TaskEnvelope) => {
      const since = lastSeqRef.current;
      lastSeqRef.current = Math.max(since, env.seq);
      switch (env.kind) {
        case 'task.snapshot':
          applySnapshot(env.payload as TaskSnapshot);
          break;
        case 'task.update':
          dispatch({ type: 'taskUpdate', view: env.payload as TaskView, seq: env.seq });
          break;
        case 'task.log':
          if (env.task_id !== null) dispatch({ type: 'log', taskId: env.task_id, line: env.payload as LogLine });
          break;
        default:
          break;
      }
      dispatch({ type: 'seq', seq: env.seq });
    },
    [applySnapshot],
  );

  const resync = useCallback(
    async (since: number) => {
      const generation = generationRef.current;
      try {
        const result = await api.tasks.events(since);
        if (generation !== generationRef.current) return;
        // REST 往返期间实时流可能已送到更新的 seq：旧 update 由 reducer 按 seq 忽略，日志按 n 去重
        for (const env of result.events) applyEnvelope(env);
        if (result.events_complete) return;
        // 更早的事件已淘汰：以 current + 日志接口校准，不假装事件完整
        const before = stateRef.current.task;
        const current = await api.tasks.current();
        if (generation !== generationRef.current) return;
        if (current.latest_seq >= lastSeqRef.current) {
          applySnapshot({ current: current.task, latest_seq: current.latest_seq, login_state: current.login_state });
        }
        if (current.task) {
          // 同一任务：补齐断线期间的日志；换了任务时 applySnapshot 已从头拉取
          if (before?.id === current.task.id && stateRef.current.lines.length > 0) await loadLogs(current.task.id, maxLineNo(stateRef.current.lines));
        } else if (before && !isTerminal(before.status)) {
          await refreshTask(before.id);
        }
      } catch {
        // 补偿失败：下一次快照 / 重连再试
      }
    },
    [applyEnvelope, applySnapshot, loadLogs, refreshTask],
  );
  resyncRef.current = resync;

  useEffect(() => {
    let closed = false;
    let attempt = 0;
    let reconnectTimer: number | undefined;
    let resyncTimer: number | undefined;
    let socket: WebSocket | null = null;
    const generation = ++generationRef.current;

    const connect = () => {
      if (closed) return;
      dispatch({ type: 'connection', value: everConnectedRef.current ? 'reconnecting' : 'connecting' });
      const scheme = window.location.protocol === 'https:' ? 'wss' : 'ws';
      // 全局通道，不带 project_id：切换方向不重连（ARCH §9.3、AC-02-10）
      socket = new WebSocket(`${scheme}://${window.location.host}/ws/tasks`);
      socket.onopen = () => {
        if (closed) return;
        attempt = 0;
        const since = lastSeqRef.current;
        const first = !everConnectedRef.current;
        everConnectedRef.current = true;
        dispatch({ type: 'connection', value: 'open' });
        // 服务端随后发送快照；重连时先记下旧 seq，再用 REST 补齐缺口
        if (!first && since > 0) {
          resyncTimer = window.setTimeout(() => void resyncRef.current(since), 50);
        }
      };
      socket.onmessage = (event) => {
        if (closed) return;
        const env = parseTaskEnvelope(event.data);
        if (env) applyEnvelope(env);
      };
      socket.onerror = () => {
        socket?.close();
      };
      socket.onclose = () => {
        if (closed) return;
        dispatch({ type: 'connection', value: everConnectedRef.current ? 'reconnecting' : 'closed' });
        attempt += 1;
        const delay = Math.min(1000 * 2 ** Math.min(attempt - 1, 5), 30000);
        reconnectTimer = window.setTimeout(connect, delay);
      };
    };

    connect();
    return () => {
      closed = true;
      everConnectedRef.current = false;
      if (generationRef.current === generation) generationRef.current += 1;
      window.clearTimeout(reconnectTimer);
      window.clearTimeout(resyncTimer);
      socket?.close();
    };
  }, [applyEnvelope]);

  // 切换方向：重新读取该方向的登录状态（快照里的视图只属于服务端当前方向）
  useEffect(() => {
    if (projectId === null) {
      dispatch({ type: 'loginState', value: null });
      return undefined;
    }
    let cancelled = false;
    api
      .loginState(projectId)
      .then((value) => {
        if (!cancelled) dispatch({ type: 'loginState', value });
      })
      .catch(() => {
        // 后端暂不可用：保留现有视图，下次快照会再带
      });
    return () => {
      cancelled = true;
    };
  }, [projectId]);

  // 任务终结后再读一次登录态：登录成功 / Cookie 失效都在终态事件之前写入
  const taskId = state.task?.id ?? null;
  const taskStatus = state.task?.status ?? null;
  useEffect(() => {
    if (taskId === null || taskStatus === null || !isTerminal(taskStatus) || projectIdRef.current === null) return undefined;
    let cancelled = false;
    api
      .loginState(projectIdRef.current)
      .then((value) => {
        if (!cancelled) dispatch({ type: 'loginState', value });
      })
      .catch(() => {
        // 同上
      });
    return () => {
      cancelled = true;
    };
  }, [taskId, taskStatus]);

  const stop = useCallback(async (): Promise<string | null> => {
    const task = stateRef.current.task;
    if (!task || isTerminal(task.status) || stoppingRef.current) return null;
    stoppingRef.current = true;
    setStopping(true);
    const generation = generationRef.current;
    try {
      const outcome = await api.tasks.stop(task.id);
      if (generation === generationRef.current && outcome.task) dispatch({ type: 'taskView', view: outcome.task });
      return null;
    } catch (e) {
      return errorMessage(e);
    } finally {
      stoppingRef.current = false;
      setStopping(false);
    }
  }, []);

  const dismiss = useCallback(() => dispatch({ type: 'dismiss' }), []);

  return { ...state, stopping, stop, dismiss };
}

export type TaskStream = ReturnType<typeof useTaskStream>;
