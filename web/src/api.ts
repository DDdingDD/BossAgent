// REST 客户端（ARCH §9.2）：同源相对路径——打包版由 Rust 托管，dev 经 Vite 代理。
// 运行时令牌由 Electron 主进程在网络层注入（webRequest），渲染进程不持有、也不在此处拼接。
// 成功响应 `{ok:true,data}` → 直接返回 data；失败 `{ok:false,code,message,details}` → ApiError。

import type {
  AgentDiagnostics,
  AgentSessionItem,
  AgentStateResponse,
  AppSettings,
  AuditItem,
  EnvReport,
  HealthResponse,
  JobDetail,
  JobList,
  JobRelated,
  JobsFilterMeta,
  ModelsResponse,
  PiMessage,
  PiModel,
  PiSnapshot,
  Project,
  ProviderUpsertBody,
  ProviderView,
  TaskCurrentResponse,
  TaskEventsResponse,
  TaskLogsResponse,
  TaskView,
  Ticket,
  StopOutcome,
  LoginStateView,
} from './types';

export class ApiError extends Error {
  readonly status: number;
  readonly code: string;
  readonly details: unknown;

  constructor(status: number, code: string, message: string, details: unknown = null) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.code = code;
    this.details = details;
  }
}

const API_BASE = '';

function buildQuery(params: Record<string, string | number | boolean | null | undefined>): string {
  const search = new URLSearchParams();
  for (const [key, value] of Object.entries(params)) {
    if (value !== undefined && value !== null && value !== '') search.set(key, String(value));
  }
  const text = search.toString();
  return text ? `?${text}` : '';
}

async function request<T>(path: string, init: RequestInit = {}): Promise<T> {
  const headers = new Headers(init.headers);
  if (init.body !== undefined && !headers.has('Content-Type')) headers.set('Content-Type', 'application/json');
  let response: Response;
  try {
    response = await fetch(`${API_BASE}${path}`, { ...init, headers, cache: 'no-store' });
  } catch (error) {
    throw new ApiError(0, 'NETWORK', `无法连接到 BossAgent 后端：${error instanceof Error ? error.message : String(error)}`);
  }
  const text = await response.text();
  let body: unknown = null;
  if (text) {
    try {
      body = JSON.parse(text);
    } catch {
      body = null;
    }
  }
  if (!response.ok) {
    const err = asErrorBody(body);
    throw new ApiError(response.status, err?.code ?? 'HTTP_ERROR', err?.message ?? `请求失败（HTTP ${response.status}）`, err?.details ?? null);
  }
  if (isRecord(body) && body.ok === true) return body.data as T;
  return body as T;
}

function asErrorBody(body: unknown): { code: string; message: string; details?: unknown } | null {
  if (!isRecord(body) || typeof body.code !== 'string' || typeof body.message !== 'string') return null;
  return { code: body.code, message: body.message, details: body.details };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null;
}

const json = (value: unknown): RequestInit => ({ method: 'POST', body: JSON.stringify(value) });
const post = (path: string): Promise<unknown> => request(path, { method: 'POST' });

export function errorMessage(error: unknown): string {
  if (error instanceof ApiError) return error.message;
  if (error instanceof Error) return error.message;
  return String(error);
}

export const api = {
  health: () => request<HealthResponse>('/api/health'),
  env: {
    get: () => request<EnvReport>('/api/env'),
    recheck: () => request<EnvReport>('/api/env/recheck', { method: 'POST' }),
  },

  projects: {
    list: () => request<{ items: Project[] }>('/api/projects').then((r) => r.items),
    current: () => request<Project>('/api/projects/current'),
    create: (name: string) => request<Project>('/api/projects', json({ name })),
    switch: (id: number) => request<Project>(`/api/projects/${id}/switch`, { method: 'POST' }),
    rename: (id: number, name: string) => request<Project>(`/api/projects/${id}`, { ...json({ name }), method: 'PATCH' }),
    remove: (id: number) => request<{ id: number; was_current: boolean }>(`/api/projects/${id}`, { method: 'DELETE' }),
    /** PATCH 语义：请求体里没出现的键沿用已保存值；400 `VALIDATION` 的 `details.errors = [{field,message}]`。 */
    updateConfig: (id: number, patch: Record<string, unknown>) => request<Project>(`/api/projects/${id}/config`, { ...json(patch), method: 'PUT' }),
  },

  settings: {
    get: () => request<AppSettings>('/api/settings'),
    update: (patch: Record<string, unknown>) => request<AppSettings>('/api/settings', { ...json(patch), method: 'PUT' }),
  },

  agent: {
    state: (since = 0) => request<AgentStateResponse>(`/api/agent/state${buildQuery({ since })}`),
    prompt: (message: string, pinnedJobId?: number) =>
      request<{ disposition: string }>('/api/agent/prompt', json({ message, pinned_job_id: pinnedJobId })),
    abort: () => post('/api/agent/abort'),
    restart: () => request<PiSnapshot>('/api/agent/restart', { method: 'POST' }),
    messages: () => request<{ messages: PiMessage[] }>('/api/agent/messages').then((r) => r.messages),
    commands: () => request<{ commands: { name: string; description: string; source: string }[] }>('/api/agent/commands').then((r) => r.commands),
    models: () => request<ModelsResponse>('/api/agent/models'),
    setModel: (provider: string, modelId: string) => request<PiModel>('/api/agent/model', { ...json({ provider, model_id: modelId }), method: 'PUT' }),
    providers: () => request<{ providers: ProviderView[]; builtin: string[]; pi_status: string }>('/api/agent/providers'),
    upsertProvider: (id: string, body: ProviderUpsertBody) =>
      request<ProviderView | null>(`/api/agent/providers/${encodeURIComponent(id)}`, { ...json(body), method: 'PUT' }),
    deleteProvider: (id: string) => request<unknown>(`/api/agent/providers/${encodeURIComponent(id)}`, { method: 'DELETE' }),
    diagnostics: () => request<AgentDiagnostics>('/api/agent/diagnostics'),
  },

  sessions: {
    list: () => request<{ items: AgentSessionItem[] }>('/api/sessions').then((r) => r.items),
    create: () => request<{ session: { id?: string; file?: string; name?: string }; item: AgentSessionItem | null }>('/api/sessions', { method: 'POST' }),
    rename: (id: number, title: string) => request<AgentSessionItem>(`/api/sessions/${id}`, { ...json({ title }), method: 'PATCH' }),
    remove: (id: number) => request<unknown>(`/api/sessions/${id}`, { method: 'DELETE' }),
    switch: (id: number) => request<{ session: unknown; item: AgentSessionItem }>(`/api/sessions/${id}/switch`, { method: 'POST' }),
  },

  confirmations: {
    list: (projectId?: number) => request<{ items: Ticket[] }>(`/api/confirmations${buildQuery({ project_id: projectId })}`).then((r) => r.items),
    approve: (id: string) => request<Ticket>(`/api/confirmations/${id}/approve`, { method: 'POST' }),
    reject: (id: string, reason?: string) => request<Ticket>(`/api/confirmations/${id}/reject`, { method: 'POST', ...(reason ? { body: JSON.stringify({ reason }), headers: { 'Content-Type': 'application/json' } } : {}) }),
  },

  audit: {
    list: (limit = 100) => request<{ items: AuditItem[] }>(`/api/audit${buildQuery({ limit })}`).then((r) => r.items),
  },

  // 任务（ARCH §9.2「任务」）；WS `/ws/tasks` 见 hooks/useTaskStream.ts
  tasks: {
    current: () => request<TaskCurrentResponse>('/api/tasks/current'),
    /** 历史任务（id 倒序）；`limit` 服务端上限 100。 */
    list: (projectId?: number, limit = 20) =>
      request<{ items: TaskView[] }>(`/api/tasks${buildQuery({ project_id: projectId, limit })}`).then((r) => r.items),
    get: (id: number) => request<TaskView>(`/api/tasks/${id}`),
    events: (since: number) => request<TaskEventsResponse>(`/api/tasks/events${buildQuery({ since })}`),
    /** `limit` 服务端上限 2000（环形缓冲大小）。 */
    logs: (id: number, since = 0, limit = 2000) => request<TaskLogsResponse>(`/api/tasks/${id}/logs${buildQuery({ since, limit })}`),
    /** 终态幂等 200；指定 id 不存在 404；运行中的是别的任务 409 `TASK_RUNNING`。 */
    stop: (id: number) => request<StopOutcome>(`/api/tasks/${id}/stop`, { method: 'POST' }),
    /** 启动登录（PRD F-02-01）：`project_id` 缺省 / null → 当前方向。409 `TASK_RUNNING` · 409 `BROWSER_BUSY` · 409 `CDP_PORT_IN_USE` · 503 `SIDECAR_UNAVAILABLE`。 */
    startLogin: (projectId?: number) => request<TaskView>('/api/tasks/login', json({ project_id: projectId ?? null })),
    /** 按已保存配置启动采集（PRD F-02-03）：400 `VALIDATION`（关键词 / 城市为空）· 409 `LOGIN_REQUIRED`，其余同登录。 */
    startCollection: (projectId?: number) => request<TaskView>('/api/tasks/collection', json({ project_id: projectId ?? null })),
    /** 断点续采（PRD F-02-05）：`file` 为上次 `stats.partial_file`，缺省用方向工作区的 crawl_partial.json；没有快照 404。 */
    processPartial: (file?: string | null, projectId?: number) =>
      request<TaskView>('/api/tasks/collection/process-partial', json({ file: file ?? null, project_id: projectId ?? null })),
  },

  /** 方向登录状态；未选择方向 404。 */
  loginState: (projectId?: number) => request<LoginStateView>(`/api/login-state${buildQuery({ project_id: projectId })}`),

  // 岗位库（PRD F-06-01 / F-06-02）；查询参数由 jobs/jobsQuery.ts 构造
  jobs: {
    /** `limit` 服务端上限 200（REST 默认 50）；`cursor` 的排序段必须与 `sort` 一致，否则 400。 */
    list: (query: Record<string, string | number>, projectId?: number) =>
      request<JobList>(`/api/jobs${buildQuery({ ...query, project_id: projectId })}`),
    /** 永远 200：在线拉取失败时回退内置筛选项表。 */
    filtersMeta: (refresh = false) => request<JobsFilterMeta>(`/api/jobs/filters/meta${buildQuery({ refresh: refresh ? 1 : undefined })}`),
    /** 读取即清零该岗位的 `is_new`；跨方向 404。 */
    get: (id: number, projectId?: number) => request<JobDetail>(`/api/jobs/${id}${buildQuery({ project_id: projectId })}`),
    related: (id: number, projectId?: number) => request<JobRelated>(`/api/jobs/${id}/related${buildQuery({ project_id: projectId })}`),
  },
};
