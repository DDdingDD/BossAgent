// `/ws/agent` 事件流（ARCH §9.3、ADR-009）：连接 → 快照 → 逐条信封。
// - 记录 last_seq；重连或服务端提示 `hint=resync` 时用 `GET /api/agent/state?since=` 补偿，
//   `events_complete=false` 则改为重载消息列表（不假装事件完整）。
// - 流式消息按 Pi 规则重建：message_update 的 delta 进 pending，message_end 的 message 为准。
// - 工具卡片状态由 tool_execution_* 驱动，重载消息时从历史 toolCall / toolResult 重建。

import { useCallback, useEffect, useReducer, useRef, useState } from 'react';
import { api } from '../api';
import type {
  AssistantMessageEvent,
  ConfirmationResolved,
  ContentBlock,
  Envelope,
  PiAgentEvent,
  PiMessage,
  PiSnapshot,
  Ticket,
  ToolCallBlock,
  ToolEnvelope,
} from '../types';
import { isRecord, safeJsonParse } from '../util';

export type ConnectionState = 'connecting' | 'open' | 'reconnecting' | 'closed';
export type ResyncNotice = 'resynced' | 'reloaded' | null;

export interface ToolRun {
  toolCallId: string;
  toolName: string;
  args?: unknown;
  status: 'running' | 'done' | 'error';
  result?: unknown;
  isError?: boolean;
  durationMs?: number;
  /** BossAgent MCP 信封（若工具结果 content[].text 是 `{ok,…}` JSON）。 */
  envelope?: ToolEnvelope;
}

export interface StreamState {
  snapshot: PiSnapshot | null;
  messages: PiMessage[];
  /** 正在流式生成的助手消息内容块。 */
  pendingBlocks: ContentBlock[] | null;
  toolRuns: Record<string, ToolRun>;
  confirmations: Record<string, Ticket>;
  lastSeq: number;
  connection: ConnectionState;
}

type Action =
  | { type: 'connection'; value: ConnectionState }
  | { type: 'reset' }
  | { type: 'snapshot'; payload: PiSnapshot }
  | { type: 'messages'; messages: PiMessage[] }
  | { type: 'agentEvent'; event: PiAgentEvent }
  | { type: 'confirmationCreated'; ticket: Ticket }
  | { type: 'confirmationResolved'; payload: ConfirmationResolved }
  | { type: 'seq'; seq: number };

const initialState: StreamState = {
  snapshot: null,
  messages: [],
  pendingBlocks: null,
  toolRuns: {},
  confirmations: {},
  lastSeq: 0,
  connection: 'connecting',
};

const READY_LIKE: PiSnapshot['status'][] = ['ready', 'streaming', 'no_model'];

/** 从 MCP 工具结果（`{content:[{type:'text',text}]}` 或 text 块数组）解析 BossAgent 信封。 */
function parseEnvelope(result: unknown): ToolEnvelope | undefined {
  const blocks = Array.isArray(result) ? result : isRecord(result) && Array.isArray(result.content) ? result.content : [];
  for (const block of blocks) {
    if (!isRecord(block) || block.type !== 'text' || typeof block.text !== 'string') continue;
    const parsed = safeJsonParse(block.text);
    if (isRecord(parsed) && typeof parsed.ok === 'boolean') return parsed as unknown as ToolEnvelope;
  }
  return undefined;
}

function toolRunsFromMessages(messages: PiMessage[]): Record<string, ToolRun> {
  const runs: Record<string, ToolRun> = {};
  for (const message of messages) {
    if (message.role === 'assistant' && Array.isArray(message.content)) {
      for (const block of message.content) {
        if (block.type === 'toolCall') {
          const call = block as ToolCallBlock;
          runs[call.id] = { toolCallId: call.id, toolName: call.name, args: call.arguments, status: 'done' };
        }
      }
    } else if (message.role === 'toolResult') {
      const id = message.toolCallId ?? '';
      runs[id] = {
        toolCallId: id,
        toolName: message.toolName ?? runs[id]?.toolName ?? '',
        args: runs[id]?.args,
        status: message.isError ? 'error' : 'done',
        isError: message.isError,
        result: message.content,
        envelope: parseEnvelope(message.content),
      };
    }
  }
  return runs;
}

function blockText(block: ContentBlock | undefined, key: 'text' | 'thinking'): string {
  if (!block) return '';
  const value = (block as Record<string, unknown>)[key];
  return typeof value === 'string' ? value : '';
}

/** 按 Pi 规则把 `assistantMessageEvent` 应用到 pending 块（docs/json.md「Reconstruct streaming messages」）。 */
function applyUpdate(blocks: ContentBlock[], event: AssistantMessageEvent): ContentBlock[] | null {
  const index = event.contentIndex ?? 0;
  const next = [...blocks];
  const current = next[index];
  switch (event.type) {
    case 'text_start':
      next[index] = { type: 'text', text: '' };
      break;
    case 'text_delta':
      next[index] = { type: 'text', text: blockText(current, 'text') + (event.delta ?? '') };
      break;
    case 'text_end':
      next[index] = { type: 'text', text: event.content ?? blockText(current, 'text') };
      break;
    case 'thinking_start':
      next[index] = { type: 'thinking', thinking: '' };
      break;
    case 'thinking_delta':
      next[index] = { type: 'thinking', thinking: blockText(current, 'thinking') + (event.delta ?? '') };
      break;
    case 'thinking_end':
      next[index] = { type: 'thinking', thinking: event.content ?? blockText(current, 'thinking') };
      break;
    case 'toolcall_start':
      next[index] = { type: 'toolCall', id: event.id ?? '', name: event.toolName ?? '', arguments: {} };
      break;
    case 'toolcall_end':
      if (event.toolCall) next[index] = event.toolCall;
      break;
    default:
      return null;
  }
  return next;
}

function withToolRun(state: StreamState, id: string, run: ToolRun): StreamState {
  return { ...state, toolRuns: { ...state.toolRuns, [id]: run } };
}

function applyAgentEvent(state: StreamState, event: PiAgentEvent): StreamState {
  switch (event.type) {
    case 'message_start': {
      const message = event.message;
      if (message.role === 'assistant') {
        return { ...state, pendingBlocks: Array.isArray(message.content) ? [...message.content] : [] };
      }
      return state;
    }
    case 'message_update': {
      if (!state.pendingBlocks) return state;
      const next = applyUpdate(state.pendingBlocks, event.assistantMessageEvent);
      return next ? { ...state, pendingBlocks: next } : state;
    }
    case 'message_end': {
      const message = event.message;
      if (message.role === 'toolResult') {
        const id = message.toolCallId ?? '';
        const previous = state.toolRuns[id];
        return withToolRun({ ...state, messages: [...state.messages, message] }, id, {
          toolCallId: id,
          toolName: message.toolName ?? previous?.toolName ?? '',
          args: previous?.args,
          status: message.isError ? 'error' : 'done',
          isError: message.isError,
          result: message.content,
          envelope: parseEnvelope(message.content),
        });
      }
      if (message.role === 'assistant' && state.pendingBlocks) {
        // 重建结果以 message_end 为准
        return { ...state, messages: [...state.messages, message], pendingBlocks: null };
      }
      return { ...state, messages: [...state.messages, message] };
    }
    case 'tool_execution_start':
      return withToolRun(state, event.toolCallId, {
        toolCallId: event.toolCallId,
        toolName: event.toolName,
        args: event.args,
        status: 'running',
      });
    case 'tool_execution_end': {
      const id = event.toolCallId;
      const previous = state.toolRuns[id];
      return withToolRun(state, id, {
        toolCallId: id,
        toolName: event.toolName || previous?.toolName || '',
        args: previous?.args,
        status: event.isError ? 'error' : 'done',
        isError: event.isError,
        result: event.result,
        envelope: parseEnvelope(event.result),
        durationMs: event.durationMs,
      });
    }
    case 'agent_settled': {
      // 中止时 Pi 仍会发 message_end；若没有，保留已收到的部分内容
      if (!state.pendingBlocks) return state;
      return {
        ...state,
        messages: [...state.messages, { role: 'assistant', content: state.pendingBlocks, stopReason: event.aborted ? 'aborted' : 'stop' }],
        pendingBlocks: null,
      };
    }
    default:
      return state;
  }
}

function reducer(state: StreamState, action: Action): StreamState {
  switch (action.type) {
    case 'connection':
      return { ...state, connection: action.value };
    case 'reset':
      // 切换方向：丢弃上一方向的消息 / 工具 / 票据，seq 与连接态保留
      return { ...initialState, connection: state.connection, lastSeq: state.lastSeq };
    case 'snapshot':
      return { ...state, snapshot: action.payload };
    case 'messages':
      return { ...state, messages: action.messages, pendingBlocks: null, toolRuns: toolRunsFromMessages(action.messages) };
    case 'seq':
      return action.seq > state.lastSeq ? { ...state, lastSeq: action.seq } : state;
    case 'confirmationCreated':
      return { ...state, confirmations: { ...state.confirmations, [action.ticket.id]: action.ticket } };
    case 'confirmationResolved': {
      const existing = state.confirmations[action.payload.id];
      if (!existing) return state;
      return {
        ...state,
        confirmations: {
          ...state.confirmations,
          [action.payload.id]: { ...existing, status: action.payload.status, reject_reason: action.payload.reason ?? existing.reject_reason },
        },
      };
    }
    case 'agentEvent':
      return applyAgentEvent(state, action.event);
    default:
      return state;
  }
}

function parseEnvelopeMessage(data: unknown): Envelope | null {
  if (typeof data !== 'string') return null;
  const parsed = safeJsonParse(data);
  if (!isRecord(parsed) || typeof parsed.kind !== 'string' || typeof parsed.seq !== 'number') return null;
  return parsed as unknown as Envelope;
}

/** 补偿时只重放确认票据事件（按 id 幂等）；消息一律以 Pi 的权威记录重载，避免与实时流交错产生重复。 */
function dispatchReplayedConfirmation(dispatch: (action: Action) => void, env: Envelope) {
  dispatch({ type: 'seq', seq: env.seq });
  if (env.kind === 'confirmation.created') dispatch({ type: 'confirmationCreated', ticket: env.payload as Ticket });
  else if (env.kind === 'confirmation.resolved') dispatch({ type: 'confirmationResolved', payload: env.payload as ConfirmationResolved });
}

export function useAgentStream(projectId: number | null) {
  const [state, dispatch] = useReducer(reducer, initialState);
  const [resyncNotice, setResyncNotice] = useState<ResyncNotice>(null);
  const lastSeqRef = useRef(0);
  const everConnectedRef = useRef(false);
  const readyRef = useRef(false);
  const sessionKeyRef = useRef<string | null>(null);
  const resyncRef = useRef<(since: number) => Promise<void>>(async () => {});

  const loadMessages = useCallback(async () => {
    try {
      const messages = await api.agent.messages();
      dispatch({ type: 'messages', messages });
    } catch {
      // Pi 未运行（Idle / Crashed）：保留现有列表，下次就绪时再加载
    }
  }, []);

  const resync = useCallback(
    async (since: number) => {
      try {
        const result = await api.agent.state(since);
        for (const env of result.events) {
          // REST 往返期间实时流可能已送到更新的 seq：只补还没见过的
          if (env.seq > lastSeqRef.current) dispatchReplayedConfirmation(dispatch, env);
        }
        await loadMessages();
        setResyncNotice(result.events_complete ? 'resynced' : 'reloaded');
      } catch {
        // 补偿失败：下一次快照 / 重连再试
      }
    },
    [loadMessages],
  );
  resyncRef.current = resync;

  const handleEnvelope = useCallback((env: Envelope) => {
    const since = lastSeqRef.current;
    lastSeqRef.current = Math.max(since, env.seq);
    dispatch({ type: 'seq', seq: env.seq });
    switch (env.kind) {
      case 'pi.state': {
        const payload = env.payload as PiSnapshot;
        dispatch({ type: 'snapshot', payload });
        // 服务端订阅方落后 → 补偿 since 之后的事件
        if (payload.hint === 'resync' || typeof payload.lagged === 'number') void resyncRef.current(since);
        break;
      }
      case 'agent.event':
        dispatch({ type: 'agentEvent', event: env.payload as PiAgentEvent });
        break;
      case 'confirmation.created':
        dispatch({ type: 'confirmationCreated', ticket: env.payload as Ticket });
        break;
      case 'confirmation.resolved':
        dispatch({ type: 'confirmationResolved', payload: env.payload as ConfirmationResolved });
        break;
      default:
        break;
    }
  }, []);

  useEffect(() => {
    let closed = false;
    let attempt = 0;
    let reconnectTimer: number | undefined;
    let resyncTimer: number | undefined;
    let socket: WebSocket | null = null;

    // 方向变化（含首次挂载）：清空上一方向的状态；本次连接视为"首次"，不触发缺口补偿提示
    dispatch({ type: 'reset' });
    everConnectedRef.current = false;
    readyRef.current = false;
    sessionKeyRef.current = null;

    const connect = () => {
      if (closed) return;
      dispatch({ type: 'connection', value: everConnectedRef.current ? 'reconnecting' : 'connecting' });
      const scheme = window.location.protocol === 'https:' ? 'wss' : 'ws';
      // 连接绑定当前方向（ARCH §9.3）：切换方向时由依赖项触发关闭并重连
      const query = projectId !== null ? `?project_id=${projectId}` : '';
      socket = new WebSocket(`${scheme}://${window.location.host}/ws/agent${query}`);
      socket.onopen = () => {
        if (closed) return;
        attempt = 0;
        const since = lastSeqRef.current;
        const first = !everConnectedRef.current;
        everConnectedRef.current = true;
        dispatch({ type: 'connection', value: 'open' });
        // 服务端随后发送最新快照；重连时先记下旧 seq，再用 REST 补齐缺口
        if (!first && since > 0) {
          resyncTimer = window.setTimeout(() => void resyncRef.current(since), 50);
        }
      };
      socket.onmessage = (event) => {
        const env = parseEnvelopeMessage(event.data);
        if (env) handleEnvelope(env);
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
      window.clearTimeout(reconnectTimer);
      window.clearTimeout(resyncTimer);
      socket?.close();
    };
  }, [projectId, handleEnvelope]);

  // Pi 就绪（或会话变化）时加载权威消息列表
  const snapshot = state.snapshot;
  useEffect(() => {
    if (!snapshot) return;
    const ready = READY_LIKE.includes(snapshot.status);
    const wasReady = readyRef.current;
    readyRef.current = ready;
    if (!ready) return;
    const key = snapshot.session?.id ?? '';
    if (!wasReady || key !== sessionKeyRef.current) {
      sessionKeyRef.current = key;
      void loadMessages();
    }
  }, [snapshot, loadMessages]);

  const pendingMessage: PiMessage | null = state.pendingBlocks ? { role: 'assistant', content: state.pendingBlocks, stopReason: 'pending' } : null;
  const clearNotice = useCallback(() => setResyncNotice(null), []);

  return { ...state, pendingMessage, resyncNotice, clearNotice };
}
