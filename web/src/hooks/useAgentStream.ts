// `/ws/agent` 事件流（ARCH §9.3、ADR-009）：连接 → 快照 → 逐条信封。
// - 记录 last_seq；重连或服务端提示 `hint=resync` 时用 `GET /api/agent/state?since=` 补偿，
//   `events_complete=false` 则重载消息列表、水合权威 open 确认票据，并递增 dataRevision 让业务页权威重拉。
// - 首次连接与每次重连都会水合 open 票据，按 id 合并，不重建消息流。
// - 流式消息按 Pi 规则重建：message_update 的 delta 进 pending，message_end 的 message 为准。
// - 工具卡片状态由 tool_execution_* 驱动，重载消息时从历史 toolCall / toolResult 重建。
// - Pi 自动重试（M6，ARCH §9.3）：auto_retry_start / auto_retry_end 只维护 `retry` 进度；出错的助手消息原样留在
//   `messages` 里，折叠与失败横幅在渲染时由 chat/retryFolding.ts、chat/connectionBanner.ts 推导。

import { useCallback, useEffect, useReducer, useRef, useState } from 'react';
import { api } from '../api';
import type {
  AssistantMessageEvent,
  ConfirmationResolved,
  ContentBlock,
  Envelope,
  InterviewSummary,
  PiAgentEvent,
  PiMessage,
  PiSnapshot,
  ProfileCounts,
  Ticket,
  ToolCallBlock,
  ToolEnvelope,
} from '../types';
import { isRecord, safeJsonParse } from '../util';

export type ConnectionState = 'connecting' | 'open' | 'reconnecting' | 'closed';
export type ResyncNotice = 'resynced' | 'reloaded' | null;

/** Pi 自动重试进行中（`auto_retry_start` 到 `auto_retry_end` 之间）。 */
export interface AutoRetry {
  attempt: number;
  maxAttempts: number;
  errorMessage: string;
}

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

export interface ConfirmationResolution {
  payload: ConfirmationResolved;
  seq: number;
}

/** `jobs.updated`（方向级，采集每批入库后发出）：岗位页据此刷新列表并提示（ARCH §5「UI 以 jobs.updated 提示评分已更新」）。 */
export interface JobsUpdated {
  seq: number;
  reason: string;
  inserted: number;
  updated: number;
  rejected: number;
}

/** `profile.updated`（档案项增删改 / 确认 / 拒绝 / 合并 / 拆分后发出）：档案页据此重拉列表与计数。 */
export interface ProfileUpdated {
  seq: number;
  /** create | update | confirm | reject | merge | split。 */
  reason: string;
  counts: ProfileCounts | null;
}

/** `conversation.update`（M4，方向级：平台写落库 / 会话同步后发出）：岗位 id → 该岗位最近一次事件的 seq，抽屉的沟通小节据此重拉。 */
export type ConversationUpdated = Record<number, number>;

/** `interview.update`（M5，方向级：面试创建 / 问答落库 / 快捷动作 / 完成 / 中止后发出）：载荷是整份面试摘要。 */
export interface InterviewUpdated {
  seq: number;
  summary: InterviewSummary;
}

export interface StreamState {
  snapshot: PiSnapshot | null;
  messages: PiMessage[];
  /** 正在流式生成的助手消息内容块。 */
  pendingBlocks: ContentBlock[] | null;
  /** Pi 自动重试中；null = 不在重试。出错的助手消息仍留在 `messages` 里（折叠在渲染时做）。 */
  retry: AutoRetry | null;
  toolRuns: Record<string, ToolRun>;
  confirmations: Record<string, Ticket>;
  /** resolved 可早于 Created / REST 水合到达；保留它以防旧 open 快照回滚状态。 */
  confirmationResolutions: Record<string, ConfirmationResolution>;
  /** 最近一次岗位库变更；只保留最新一条，页面按 seq 去重。 */
  jobsUpdated: JobsUpdated | null;
  /** 最近一次档案变更；只保留最新一条，页面按 seq 去重。 */
  profileUpdated: ProfileUpdated | null;
  /** 每个岗位最近一次会话变更的 seq（全量同步会连续发出多条，只留最新一条会让先到的岗位漏刷新）。 */
  conversationUpdated: ConversationUpdated;
  /** 每场面试最近一次变更（面试 id → seq + 摘要）：对话页横幅跟进当前会话的那场，抽屉 / 面试页按岗位或 id 找到自己的。 */
  interview: Record<number, InterviewUpdated>;
  /** 用户已关闭的「报告已生成」横幅；只按面试 id 屏蔽，新面试不受影响。 */
  dismissedInterviewId: number | null;
  /** 补偿事件不完整时递增；业务页面据此做权威重载。 */
  dataRevision: number;
  lastSeq: number;
  connection: ConnectionState;
}

export type Action =
  | { type: 'connection'; value: ConnectionState }
  | { type: 'reset' }
  | { type: 'snapshot'; payload: PiSnapshot }
  | { type: 'messages'; messages: PiMessage[] }
  | { type: 'agentEvent'; event: PiAgentEvent }
  | { type: 'confirmationCreated'; ticket: Ticket }
  | { type: 'confirmationResolved'; payload: ConfirmationResolved; seq?: number }
  | { type: 'confirmationsHydrated'; tickets: Ticket[]; knownIds: string[] }
  | { type: 'jobsUpdated'; payload: unknown; seq: number }
  | { type: 'profileUpdated'; payload: unknown; seq: number }
  | { type: 'conversationUpdated'; jobId: number; seq: number }
  | { type: 'interviewUpdated'; summary: InterviewSummary; seq: number }
  | { type: 'interviewDismissed'; id: number }
  | { type: 'dataReload' }
  | { type: 'seq'; seq: number };

export const initialState: StreamState = {
  snapshot: null,
  messages: [],
  pendingBlocks: null,
  retry: null,
  toolRuns: {},
  confirmations: {},
  confirmationResolutions: {},
  jobsUpdated: null,
  profileUpdated: null,
  conversationUpdated: {},
  interview: {},
  dismissedInterviewId: null,
  dataRevision: 0,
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

function isOpenTicket(ticket: Ticket): boolean {
  return ticket.status === 'pending' || ticket.status === 'approved';
}

function statusRank(status: Ticket['status']): number {
  if (status === 'pending') return 0;
  if (status === 'approved') return 1;
  return 2;
}

function mergeTicket(existing: Ticket | undefined, incoming: Ticket, resolution?: ConfirmationResolution): Ticket {
  let merged = incoming;
  if (existing && statusRank(existing.status) > statusRank(incoming.status)) {
    merged = { ...incoming, status: existing.status, reject_reason: existing.reject_reason };
  }
  if (!resolution) return merged;
  return {
    ...merged,
    status: resolution.payload.status,
    reject_reason: resolution.payload.reason ?? merged.reject_reason,
  };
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
    case 'auto_retry_start':
      // Pi 进入退避重试：只记进度，出错的助手消息仍留在 messages 里（折叠在渲染时做）
      return { ...state, retry: parseAutoRetry(event) ?? state.retry };
    case 'auto_retry_end':
      return state.retry ? { ...state, retry: null } : state;
    case 'agent_settled': {
      // 中止时 Pi 仍会发 message_end；若没有，保留已收到的部分内容
      const base = state.retry ? { ...state, retry: null } : state;
      if (!state.pendingBlocks) return base;
      return {
        ...base,
        messages: [...state.messages, { role: 'assistant', content: state.pendingBlocks, stopReason: event.aborted ? 'aborted' : 'stop' }],
        pendingBlocks: null,
      };
    }
    default:
      return state;
  }
}

/** `auto_retry_start` 载荷 `{attempt, maxAttempts, delayMs, errorMessage}`；非正整数按 0、非字符串按空串处理。 */
export function parseAutoRetry(event: PiAgentEvent): AutoRetry | null {
  if (event.type !== 'auto_retry_start') return null;
  const positive = (value: number) => (Number.isSafeInteger(value) && value > 0 ? value : 0);
  return { attempt: positive(event.attempt), maxAttempts: positive(event.maxAttempts), errorMessage: typeof event.errorMessage === 'string' ? event.errorMessage : '' };
}

/** `jobs.updated` 载荷 `{reason, inserted, updated, rejected}`；缺字段按 0 处理（`rescore` 为档案确认后的全库重评分）。 */
export function parseJobsUpdated(payload: unknown, seq: number): JobsUpdated {
  const record = isRecord(payload) ? payload : {};
  const count = (key: string) => (typeof record[key] === 'number' ? (record[key] as number) : 0);
  return {
    seq,
    reason: typeof record.reason === 'string' ? record.reason : '',
    inserted: count('inserted'),
    updated: count('updated'),
    rejected: count('rejected'),
  };
}

/** `profile.updated` 载荷 `{reason, counts}`；counts 形状不符时记 null（页面以列表接口的计数为准）。 */
export function parseProfileUpdated(payload: unknown, seq: number): ProfileUpdated {
  const record = isRecord(payload) ? payload : {};
  const raw = isRecord(record.counts) ? record.counts : null;
  const count = (key: string) => (typeof raw?.[key] === 'number' ? (raw[key] as number) : 0);
  return {
    seq,
    reason: typeof record.reason === 'string' ? record.reason : '',
    counts: raw ? { pending: count('pending'), confirmed: count('confirmed'), rejected: count('rejected') } : null,
  };
}

/** `conversation.update` 载荷 `{conversation_id, job_id, last_message_at, last_direction, delivery_state, wechat_exchange_state}`；岗位 id 非法 → 0（页面按岗位匹配，不会命中）。 */
export function parseConversationUpdated(payload: unknown): { jobId: number; conversationId: number | null } {
  const record = isRecord(payload) ? payload : {};
  const jobId = record.job_id;
  return {
    jobId: typeof jobId === 'number' && Number.isSafeInteger(jobId) && jobId > 0 ? jobId : 0,
    conversationId: typeof record.conversation_id === 'number' ? record.conversation_id : null,
  };
}

/** `interview.update` 载荷 = `InterviewSummary`；缺少 id / 岗位 / 状态 / Pi 会话的摘要不可用 → null（事件丢弃）。计数缺省 0。 */
export function parseInterviewSummary(payload: unknown): InterviewSummary | null {
  if (!isRecord(payload)) return null;
  const id = positiveInt(payload.id);
  const jobId = positiveInt(payload.job_id);
  const status = typeof payload.status === 'string' ? payload.status : null;
  const sessionId = typeof payload.pi_session_id === 'string' ? payload.pi_session_id : null;
  const job: Record<string, unknown> = isRecord(payload.job) ? payload.job : {};
  const count = (key: string) => (typeof payload[key] === 'number' ? (payload[key] as number) : 0);
  if (id === null || jobId === null || status === null || sessionId === null) return null;
  const text = (value: unknown) => (typeof value === 'string' ? value : '');
  return {
    id,
    project_id: count('project_id'),
    job_id: jobId,
    job: { id: jobId, title: text(job.title), company: text(job.company), city: text(job.city), salary_text: text(job.salary_text) },
    mode: text(payload.mode),
    difficulty: typeof payload.difficulty === 'string' ? payload.difficulty : null,
    question_target: typeof payload.question_target === 'number' ? payload.question_target : null,
    status,
    pi_session_id: sessionId,
    asked: count('asked'),
    answered: count('answered'),
    hint_count: count('hint_count'),
    skip_count: count('skip_count'),
    total_score: typeof payload.total_score === 'number' ? payload.total_score : null,
    started_at: text(payload.started_at),
    ended_at: typeof payload.ended_at === 'string' ? payload.ended_at : null,
  };
}

function positiveInt(value: unknown): number | null {
  return typeof value === 'number' && Number.isSafeInteger(value) && value > 0 ? value : null;
}

export function reducer(state: StreamState, action: Action): StreamState {
  switch (action.type) {
    case 'connection':
      return { ...state, connection: action.value };
    case 'reset':
      // 切换方向：丢弃上一方向的消息 / 工具 / 票据，seq 与连接态保留
      return { ...initialState, connection: state.connection, lastSeq: state.lastSeq };
    case 'snapshot': {
      // Pi 已不在生成中：自动重试必然已结束（漏掉结束事件时不留下「重试中」）
      return { ...state, snapshot: action.payload, retry: action.payload.status === 'streaming' ? state.retry : null };
    }
    case 'messages':
      return { ...state, messages: action.messages, pendingBlocks: null, toolRuns: toolRunsFromMessages(action.messages) };
    case 'jobsUpdated':
      if (state.jobsUpdated && action.seq <= state.jobsUpdated.seq) return state;
      return { ...state, jobsUpdated: parseJobsUpdated(action.payload, action.seq) };
    case 'profileUpdated':
      if (state.profileUpdated && action.seq <= state.profileUpdated.seq) return state;
      return { ...state, profileUpdated: parseProfileUpdated(action.payload, action.seq) };
    case 'conversationUpdated': {
      const seen = state.conversationUpdated[action.jobId];
      if (seen !== undefined && action.seq <= seen) return state;
      return { ...state, conversationUpdated: { ...state.conversationUpdated, [action.jobId]: action.seq } };
    }
    case 'interviewUpdated': {
      // 问答每落库一次就发一条：按面试 id 只留最新 seq 的摘要
      const seen = state.interview[action.summary.id];
      if (seen !== undefined && action.seq <= seen.seq) return state;
      return { ...state, interview: { ...state.interview, [action.summary.id]: { seq: action.seq, summary: action.summary } } };
    }
    case 'interviewDismissed':
      return { ...state, dismissedInterviewId: action.id };
    case 'dataReload':
      return { ...state, dataRevision: state.dataRevision + 1 };
    case 'seq':
      return action.seq > state.lastSeq ? { ...state, lastSeq: action.seq } : state;
    case 'confirmationCreated': {
      const id = action.ticket.id;
      const ticket = mergeTicket(state.confirmations[id], action.ticket, state.confirmationResolutions[id]);
      return { ...state, confirmations: { ...state.confirmations, [id]: ticket } };
    }
    case 'confirmationResolved': {
      const id = action.payload.id;
      const previous = state.confirmationResolutions[id];
      if (previous && action.seq !== undefined && action.seq <= previous.seq) return state;
      const resolution = { payload: action.payload, seq: action.seq ?? previous?.seq ?? 0 };
      const existing = state.confirmations[id];
      return {
        ...state,
        confirmations: existing
          ? { ...state.confirmations, [id]: mergeTicket(existing, existing, resolution) }
          : state.confirmations,
        confirmationResolutions: { ...state.confirmationResolutions, [id]: resolution },
      };
    }
    case 'confirmationsHydrated': {
      const serverIds = new Set(action.tickets.map((ticket) => ticket.id));
      const knownIds = new Set(action.knownIds);
      const confirmations = { ...state.confirmations };
      // 只清理请求发出前已知的 open 项；请求期间 WS 新见到的票据不受旧快照影响。
      for (const [id, ticket] of Object.entries(state.confirmations)) {
        if (knownIds.has(id) && isOpenTicket(ticket) && !serverIds.has(id)) delete confirmations[id];
      }
      for (const ticket of action.tickets) {
        confirmations[ticket.id] = mergeTicket(confirmations[ticket.id], ticket, state.confirmationResolutions[ticket.id]);
      }
      return { ...state, confirmations };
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

/** 实时流与 REST 补偿共用的业务事件分发；消息仍以 Pi 权威记录重载，避免重复。 */
export function dispatchDataEvent(dispatch: (action: Action) => void, env: Envelope, knownIds: Set<string>) {
  dispatch({ type: 'seq', seq: env.seq });
  switch (env.kind) {
    case 'confirmation.created': {
      const ticket = env.payload as Ticket;
      knownIds.add(ticket.id);
      dispatch({ type: 'confirmationCreated', ticket });
      break;
    }
    case 'confirmation.resolved': {
      const payload = env.payload as ConfirmationResolved;
      knownIds.add(payload.id);
      dispatch({ type: 'confirmationResolved', payload, seq: env.seq });
      break;
    }
    case 'jobs.updated':
      dispatch({ type: 'jobsUpdated', payload: env.payload, seq: env.seq });
      break;
    case 'profile.updated':
      dispatch({ type: 'profileUpdated', payload: env.payload, seq: env.seq });
      break;
    case 'conversation.update': {
      const parsed = parseConversationUpdated(env.payload);
      if (parsed.jobId > 0) dispatch({ type: 'conversationUpdated', jobId: parsed.jobId, seq: env.seq });
      break;
    }
    case 'interview.update': {
      const summary = parseInterviewSummary(env.payload);
      if (summary) dispatch({ type: 'interviewUpdated', summary, seq: env.seq });
      break;
    }
    default:
      break;
  }
}

export function useAgentStream(projectId: number | null) {
  const [state, dispatch] = useReducer(reducer, initialState);
  const [resyncNotice, setResyncNotice] = useState<ResyncNotice>(null);
  const lastSeqRef = useRef(0);
  const everConnectedRef = useRef(false);
  const readyRef = useRef(false);
  const sessionKeyRef = useRef<string | null>(null);
  const streamGenerationRef = useRef(0);
  const confirmationRequestRef = useRef(0);
  const confirmationIdsRef = useRef(new Set<string>());
  const resyncRef = useRef<(since: number) => Promise<void>>(async () => {});
  const hydrateConfirmationsRef = useRef<() => void>(() => {});

  const loadMessages = useCallback(async (generation = streamGenerationRef.current) => {
    try {
      const messages = await api.agent.messages();
      if (generation === streamGenerationRef.current) dispatch({ type: 'messages', messages });
    } catch {
      // Pi 未运行（Idle / Crashed）：保留现有列表，下次就绪时再加载
    }
  }, []);

  const resync = useCallback(
    async (since: number) => {
      const generation = streamGenerationRef.current;
      try {
        const result = await api.agent.state(since);
        if (generation !== streamGenerationRef.current) return;
        for (const env of result.events) {
          // REST 往返期间实时流可能已送到更新的 seq：只补还没见过的
          if (env.seq > lastSeqRef.current) {
            lastSeqRef.current = env.seq;
            dispatchDataEvent(dispatch, env, confirmationIdsRef.current);
          }
        }
        await loadMessages(generation);
        if (generation !== streamGenerationRef.current) return;
        if (!result.events_complete) {
          dispatch({ type: 'dataReload' });
          hydrateConfirmationsRef.current();
        }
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
    if (env.kind === 'confirmation.created' || env.kind === 'confirmation.resolved' || env.kind === 'jobs.updated' || env.kind === 'profile.updated' || env.kind === 'conversation.update' || env.kind === 'interview.update') {
      dispatchDataEvent(dispatch, env, confirmationIdsRef.current);
      return;
    }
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
    const generation = ++streamGenerationRef.current;
    dispatch({ type: 'reset' });
    confirmationIdsRef.current.clear();
    everConnectedRef.current = false;
    readyRef.current = false;
    sessionKeyRef.current = null;

    const hydrateConfirmations = () => {
      const requestId = ++confirmationRequestRef.current;
      const knownIds = Array.from(confirmationIdsRef.current);
      void api.confirmations
        .list(projectId ?? undefined)
        .then((tickets) => {
          // 只接收当前方向、最新一次水合；effect cleanup 后的迟到 Promise 直接丢弃。
          if (closed || generation !== streamGenerationRef.current || requestId !== confirmationRequestRef.current) return;
          for (const ticket of tickets) confirmationIdsRef.current.add(ticket.id);
          dispatch({ type: 'confirmationsHydrated', tickets, knownIds });
        })
        .catch(() => {
          // 快照补偿或下次重连会重试；保留 WS 已送到的票据。
        });
    };
    hydrateConfirmationsRef.current = hydrateConfirmations;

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
        hydrateConfirmations();
        // 服务端随后发送最新快照；重连时先记下旧 seq，再用 REST 补齐缺口
        if (!first && since > 0) {
          resyncTimer = window.setTimeout(() => void resyncRef.current(since), 50);
        }
      };
      socket.onmessage = (event) => {
        if (closed) return;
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
      confirmationRequestRef.current += 1;
      if (streamGenerationRef.current === generation) {
        streamGenerationRef.current += 1;
        hydrateConfirmationsRef.current = () => {};
      }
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
  const dismissInterview = useCallback((id: number) => dispatch({ type: 'interviewDismissed', id }), []);

  return { ...state, pendingMessage, resyncNotice, clearNotice, dismissInterview };
}
