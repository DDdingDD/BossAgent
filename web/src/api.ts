// REST 客户端（ARCH §9.2）：同源相对路径——打包版由 Rust 托管，dev 经 Vite 代理。
// 运行时令牌由 Electron 主进程在网络层注入（webRequest），渲染进程不持有、也不在此处拼接。
// 成功响应 `{ok:true,data}` → 直接返回 data；失败 `{ok:false,code,message,details}` → ApiError。

import type {
  AgentDiagnostics,
  AgentSessionItem,
  AgentStateResponse,
  AppSettings,
  AttemptStatus,
  AuditItem,
  BreakerResetResult,
  BreakerScope,
  BrowserFocusResult,
  CandidateCard,
  CandidatePage,
  ContentBlockInput,
  ConversationDetail,
  ConversationPage,
  ConversationUnread,
  DecisionInput,
  EnvReport,
  HealthResponse,
  ImportOutcome,
  ImportPick,
  ImportPreview,
  InterviewActionKind,
  InterviewDetail,
  InterviewStatus,
  InterviewSummary,
  JobDetail,
  JobList,
  JobRelated,
  JobsFilterMeta,
  ModelsResponse,
  PageProbeReport,
  PiMessage,
  PiModel,
  PiSnapshot,
  ProfileCounts,
  ProfileItem,
  ProfilePage,
  ProfileSummaryView,
  ProbeFlow,
  Project,
  ProviderUpsertBody,
  ProviderView,
  ResumeText,
  ResumeView,
  SyncReport,
  SuggestionSummary,
  SuggestionView,
  TailoredSummary,
  TailoredView,
  TaskCurrentResponse,
  TaskEventsResponse,
  TaskLogsResponse,
  TaskView,
  Ticket,
  StopOutcome,
  LoginStateView,
  WorkspacePaths,
  WriteAttemptView,
  WriteChannel,
  WriteOutcome,
  WritePreviewResponse,
} from './types';
import { attachmentFilename, localFileStamp } from './util';

/** 平台写预览体（`POST /api/jobs/:id/{greeting,message,wechat}/preview`）：`channel` 缺省按动作（招呼 / 换微信 page，消息 mqtt）；`text` 仅消息。 */
export interface WritePreviewBody {
  channel?: WriteChannel;
  text?: string;
}

/** 平台写执行体（`…/execute`）：须带上已批准票据的 id，并重传与预览完全相同的 `channel` / `text`（指纹校验）。 */
export interface WriteExecuteBody extends WritePreviewBody {
  confirmation_id: string;
}

/** REST 路径段 ↔ 票据动作名（`exchange_wechat` 的路径段是 `wechat`）。 */
export type WritePathAction = 'greeting' | 'message' | 'wechat';

/** `GET /api/audit` 查询参数（全部可选）：`limit` 1–500；`cursor` 为上一页最后一条的 id。 */
export interface AuditListParams {
  limit?: number;
  project_id?: number;
  action?: string;
  result?: string;
  cursor?: number;
}

/** `POST /api/dev/page-probe` 请求体：`open_detail` 缺省 true（greet 流程点岗位卡片开详情面板）；`city_code` 覆盖搜索页城市码。 */
export interface PageProbeBody {
  job_id: number;
  flow: ProbeFlow;
  open_detail?: boolean;
  city_code?: number;
}

/** `POST /api/profile/items` 请求体（手动 / 对话来源；简历来源只能由解析工具写入）。 */
export interface ProfileItemBody {
  kind: string;
  label: string;
  detail?: Record<string, unknown>;
  /** 仅 skill 可设。 */
  proficiency?: string | null;
  source?: 'manual' | 'conversation';
  source_quote?: string;
  source_ref?: Record<string, unknown>;
}

/** `PATCH /api/profile/items/:id`：缺省字段保持不变；`proficiency: null` 清除；`status` 只接受 `pending`（恢复已拒绝项）。 */
export interface ProfileItemPatch {
  label?: string;
  detail?: Record<string, unknown>;
  proficiency?: string | null;
  status?: 'pending';
}

export interface ProfileListQuery {
  status: string;
  /** 空串 / 缺省 = 全部类型。 */
  kind?: string;
  cursor?: string | null;
  limit?: number;
}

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
  // multipart 的 Content-Type（含 boundary）由运行时生成，手动设置会让服务端解析不出字段
  if (init.body !== undefined && !(init.body instanceof FormData) && !headers.has('Content-Type')) {
    headers.set('Content-Type', 'application/json');
  }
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

/** multipart 上传（简历）：响应信封与错误映射与 [`request`] 相同。 */
export function upload<T>(path: string, form: FormData): Promise<T> {
  return request<T>(path, { method: 'POST', body: form });
}

/** 把 Blob 交给浏览器下载（临时 object URL + `<a download>`）；桌面主进程的 `will-download` 负责另存对话框。 */
function saveViaAnchor(blob: Blob, fileName: string): void {
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement('a');
  anchor.href = url;
  anchor.download = fileName;
  document.body.appendChild(anchor);
  anchor.click();
  anchor.remove();
  // 过早 revoke 会让下载读不到内容
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

/**
 * 下载非 JSON 信封的附件（诊断包）。出错时后端仍回错误信封 → `ApiError`；成功后把 Blob 交给 `save`。
 * 文件名取 `Content-Disposition`，缺失时为 `<prefix>-<本地 YYYYMMDD-HHMMSS>.zip`。返回实际文件名。
 */
export async function downloadAttachment(path: string, prefix: string, save: (blob: Blob, fileName: string) => void = saveViaAnchor): Promise<string> {
  let response: Response;
  try {
    response = await fetch(`${API_BASE}${path}`, { cache: 'no-store' });
  } catch (error) {
    throw new ApiError(0, 'NETWORK', `无法连接到 BossAgent 后端：${error instanceof Error ? error.message : String(error)}`);
  }
  if (!response.ok) {
    const err = asErrorBody(safeJsonParse(await response.text()));
    throw new ApiError(response.status, err?.code ?? 'HTTP_ERROR', err?.message ?? `请求失败（HTTP ${response.status}）`, err?.details ?? null);
  }
  const fileName = attachmentFilename(response.headers.get('Content-Disposition'), `${prefix}-${localFileStamp()}.zip`);
  save(await response.blob(), fileName);
  return fileName;
}

function asErrorBody(body: unknown): { code: string; message: string; details?: unknown } | null {
  if (!isRecord(body) || typeof body.code !== 'string' || typeof body.message !== 'string') return null;
  return { code: body.code, message: body.message, details: body.details };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null;
}

/** 附件下载里的错误信封解析（正文不是 JSON 时 `safeJsonParse` 返回 undefined → 通用 HTTP 错误）。 */
function safeJsonParse(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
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
    /** 解除熔断（PRD F-09-09）：`scope` 为 send / page_write；审计 `breaker.reset` 并推送同名事件。 */
    breakerReset: (scope: BreakerScope) => request<BreakerResetResult>('/api/settings/breaker/reset', json({ scope })),
  },

  // 数据目录与诊断包（M6，PRD F-09-05；ARCH §12.2）：都是 REST-only，不给 Agent 工具
  workspace: {
    /** 数据目录各路径（只读、不审计）：备份 = 关闭应用后整体复制 `home`。 */
    paths: () => request<WorkspacePaths>('/api/workspace/paths'),
  },
  diagnostics: {
    /** 导出诊断包（白名单文件 + 逐行打码的 ZIP；审计 `diagnostics.export`）→ 实际文件名。 */
    download: () => downloadAttachment('/api/diagnostics', 'bossagent-diagnostics'),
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
    /** 「从我的 Pi 配置导入」（ADR-031）：只读预览源目录（缺省 `~/.pi/agent`）里的 provider；响应里只有打码后的 Key，不审计。 */
    importPreview: (sourceDir?: string) => request<ImportPreview>('/api/agent/config-import/preview', json({ source_dir: sourceDir?.trim() || undefined })),
    /** 把勾选的 provider 复制进自管 models.json（审计 `pi.config.import`）；确有写入则 Pi 随之重启。 */
    importApply: (picks: ImportPick[], sourceDir?: string) => request<ImportOutcome>('/api/agent/config-import/apply', json({ source_dir: sourceDir?.trim() || undefined, picks })),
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
    /** 审计日志（M6 查看器）：按 id 倒序；`action` 为动作名前缀，`cursor` 为上一页最后一条的 id；还有更早记录时 `next_cursor` 非空。 */
    list: (params: AuditListParams = {}) =>
      request<{ items: AuditItem[]; next_cursor: number | null }>(`/api/audit${buildQuery({ limit: params.limit, project_id: params.project_id, action: params.action, result: params.result, cursor: params.cursor })}`),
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
    /** 加入 / 更新候选（PRD F-05-03）：400 `VALIDATION{reason:"illegal_transition", from, to, reachable}`；岗位不存在 404。 */
    setCandidate: (id: number, body: { status: string; note?: string | null }, projectId?: number) =>
      request<CandidateCard>(`/api/jobs/${id}/candidate${buildQuery({ project_id: projectId })}`, { ...json(body), method: 'PUT' }),
    /** 移出候选；不是候选 → 404。 */
    removeCandidate: (id: number, projectId?: number) =>
      request<{ removed: boolean }>(`/api/jobs/${id}/candidate${buildQuery({ project_id: projectId })}`, { method: 'DELETE' }),
  },

  /** 候选列表（PRD F-05-03）：`limit` 服务端上限 200；游标 `<updated_at>|<job_id>`。 */
  candidates: {
    list: (query: { status?: string; cursor?: string | null; limit?: number }, projectId?: number) =>
      request<CandidatePage>(`/api/candidates${buildQuery({ ...query, project_id: projectId })}`),
  },

  // 简历版本（PRD F-03-01 / F-03-05）：只收 md / txt / pdf / docx，≤ 10 MB；错误 `VALIDATION{field:"file", reason}` / `PARSE_FAILED{reason}`
  resumes: {
    upload: (file: File, projectId?: number) => {
      const form = new FormData();
      form.append('file', file);
      return upload<ResumeView>(`/api/resumes${buildQuery({ project_id: projectId })}`, form);
    },
    /** 新版本在前。 */
    list: (projectId?: number) => request<{ items: ResumeView[] }>(`/api/resumes${buildQuery({ project_id: projectId })}`).then((r) => r.items),
    get: (id: number, projectId?: number) => request<ResumeView>(`/api/resumes/${id}${buildQuery({ project_id: projectId })}`),
    /** 提取文本（≤ 200 KB）；文件缺失 404。 */
    text: (id: number, projectId?: number) => request<ResumeText>(`/api/resumes/${id}/text${buildQuery({ project_id: projectId })}`),
  },

  // 档案项（PRD F-03-03 / F-03-04 / F-03-06 / F-03-07）：写操作由服务端发布 profile.updated
  profile: {
    /** `id` 升序（录入顺序）；`limit` 服务端上限 200；返回三种状态的计数。 */
    list: (query: ProfileListQuery, projectId?: number) => request<ProfilePage>(`/api/profile/items${buildQuery({ ...query, project_id: projectId })}`),
    /** 单项（对话 `[P-n]` 定位用）；已合并 / 已拆分 → 404。 */
    get: (id: number, projectId?: number) => request<ProfileItem>(`/api/profile/items/${id}${buildQuery({ project_id: projectId })}`),
    create: (body: ProfileItemBody, projectId?: number) => request<ProfileItem>(`/api/profile/items${buildQuery({ project_id: projectId })}`, json(body)),
    /** 编辑已确认 / 已拒绝项的内容 → 回到 pending。 */
    patch: (id: number, patch: ProfileItemPatch, projectId?: number) =>
      request<ProfileItem>(`/api/profile/items/${id}${buildQuery({ project_id: projectId })}`, { ...json(patch), method: 'PATCH' }),
    /** `{ ids }`（全部须为 pending）→ `{ confirmed, counts }`；违规 id 见 `details.ids`。 */
    confirm: (ids: number[], projectId?: number) =>
      request<{ confirmed: number; counts: ProfileCounts }>(`/api/profile/items/confirm${buildQuery({ project_id: projectId })}`, json({ ids })),
    /** `{ ids }`（pending / confirmed）→ `{ rejected, counts }`。 */
    reject: (ids: number[], projectId?: number) =>
      request<{ rejected: number; counts: ProfileCounts }>(`/api/profile/items/reject${buildQuery({ project_id: projectId })}`, json({ ids })),
    /** `{ ids（≥ 2，同类型、均 pending）, label, detail, proficiency? }` → 新的 pending 项。 */
    merge: (body: { ids: number[]; label: string; detail: Record<string, unknown>; proficiency?: string | null }, projectId?: number) =>
      request<ProfileItem>(`/api/profile/items/merge${buildQuery({ project_id: projectId })}`, json(body)),
    /** 原项须 pending；`{ items: [{ label, detail, proficiency? }] }`（2–10）→ `{ items }`。 */
    split: (id: number, items: { label: string; detail: Record<string, unknown>; proficiency?: string | null }[], projectId?: number) =>
      request<{ items: ProfileItem[] }>(`/api/profile/items/${id}/split${buildQuery({ project_id: projectId })}`, json({ items })),
    /** 只含已确认项；没有已确认项 → null。 */
    summary: (projectId?: number) => request<ProfileSummaryView | null>(`/api/profile/summary${buildQuery({ project_id: projectId })}`),
  },

  // 建议审阅（PRD F-07-02 / F-07-03）：审阅决定与重新绑定不改 revision（只有重新生成才递增）
  suggestions: {
    /** 方向内的建议草案摘要（最近更新在前）。 */
    list: (projectId?: number) => request<SuggestionSummary[]>(`/api/suggestions${buildQuery({ project_id: projectId })}`),
    /** 岗位当前的草案；没有 → null；岗位跨方向 404。 */
    byJob: (jobId: number, projectId?: number) => request<SuggestionView | null>(`/api/jobs/${jobId}/suggestions${buildQuery({ project_id: projectId })}`),
    get: (id: number, projectId?: number) => request<SuggestionView>(`/api/suggestions/${id}${buildQuery({ project_id: projectId })}`),
    /**
     * 保存审阅决定（整单原子）：`decision` 省略的条目沿用已有决定；`edited_text` 省略 = 清除已保存的编辑。
     * 409 `REV_CONFLICT{expected_revision,current_revision}`（草案已重新生成）；400 / 422 带 `details.item_id`。
     */
    putDecisions: (id: number, body: { revision: number; decisions: DecisionInput[] }, projectId?: number) =>
      request<SuggestionView>(`/api/suggestions/${id}/decisions${buildQuery({ project_id: projectId })}`, { ...json(body), method: 'PUT' }),
    /** 用已确认档案项重新绑定一条建议：风险重评、决定重置为 pending（保留编辑文本）。 */
    rebind: (id: number, itemId: number, body: { revision: number; profile_item_ids: number[] }, projectId?: number) =>
      request<SuggestionView>(`/api/suggestions/${id}/items/${itemId}/rebind${buildQuery({ project_id: projectId })}`, json(body)),
  },

  // 定制简历（PRD F-07-04 / F-07-05）：编辑器保存 = PUT 全量内容块；与上一版完全相同的块不再校验证据
  tailored: {
    /** 方向内的定制简历摘要（最近更新在前）；给 `jobId` 只取该岗位的。 */
    list: (projectId?: number, jobId?: number) => request<TailoredSummary[]>(`/api/tailored${buildQuery({ project_id: projectId, job_id: jobId })}`),
    get: (id: number, projectId?: number) => request<TailoredView>(`/api/tailored/${id}${buildQuery({ project_id: projectId })}`),
    /**
     * 保存编辑（全部内容块）：返回最新视图（`revision+1`，文件重写）。
     * 409 `REV_CONFLICT{expected_revision,current_revision}`（别处已保存）；400 `VALIDATION` / 422 `EVIDENCE_*` 带 `details.block_id`。
     */
    update: (id: number, body: { revision: number; content_blocks: ContentBlockInput[] }, projectId?: number) =>
      request<TailoredView>(`/api/tailored/${id}${buildQuery({ project_id: projectId })}`, { ...json(body), method: 'PUT' }),
  },

  // HR 会话（M4，PRD F-10-01 / F-10-02）：缺省只读本地缓存；refresh / sync 才经平台拉取并落库（需当前方向已登录，否则 COOKIE_NOT_READY）
  conversations: {
    /** 最近消息在前，每页 50 条。 */
    list: (projectId?: number, page = 1) => request<ConversationPage>(`/api/conversations${buildQuery({ project_id: projectId, page })}`),
    /** `limit` 缺省 20、上限 50；会话跨方向 404。 */
    get: (id: number, projectId?: number, limit?: number) => request<ConversationDetail>(`/api/conversations/${id}${buildQuery({ project_id: projectId, limit })}`),
    /** 单岗位会话；平台上没有会话 → null；岗位跨方向 404。 */
    byJob: (jobId: number, projectId?: number, refresh = false, limit?: number) =>
      request<ConversationDetail | null>(`/api/jobs/${jobId}/conversation${buildQuery({ project_id: projectId, refresh: refresh ? 1 : undefined, limit })}`),
    /** 经平台拉取该岗位的最新会话与历史并落库（刷新对话）。 */
    syncJob: (jobId: number, projectId?: number, limit?: number) =>
      request<ConversationDetail | null>(`/api/jobs/${jobId}/conversation/sync${buildQuery({ project_id: projectId, limit })}`, { method: 'POST' }),
    /** 全量同步好友列表与各会话历史。 */
    syncAll: (projectId?: number) => request<SyncReport>(`/api/conversations/sync${buildQuery({ project_id: projectId })}`, { method: 'POST' }),
    /** 方向内未读 > 0 的岗位（M6，PRD F-06）：只读，不标记已读——只有上面的详情读取与本人发送成功会清零。 */
    unread: (projectId?: number) => request<ConversationUnread[]>(`/api/conversations/unread${buildQuery({ project_id: projectId })}`),
  },

  // 平台写（M4，PRD F-10-04…08；ARCH §10.2）：预览出票 → 界面批准 → execute 重传同一参数（ADR-015）；UI 批准本身不执行写入
  messaging: {
    /** 只读预检并签发 pending 票据（目标已达成时直接返回 outcome、不出票）；400 `VALIDATION` · 409 `THROTTLED` / `BROWSER_BUSY` · 429 · 503 `BREAKER_OPEN` 等不出票。 */
    preview: (action: WritePathAction, jobId: number, body: WritePreviewBody, projectId?: number) =>
      request<WritePreviewResponse>(`/api/jobs/${jobId}/${action}/preview${buildQuery({ project_id: projectId })}`, json(body)),
    /** 票据须已批准：未批准 / 参数不符 409，已消费或过期 410；`attempt.status` 说明点前 released 还是已执行。 */
    execute: (action: WritePathAction, jobId: number, body: WriteExecuteBody, projectId?: number) =>
      request<WriteOutcome>(`/api/jobs/${jobId}/${action}/execute${buildQuery({ project_id: projectId })}`, json(body)),
  },

  // 「在浏览器中查看」（M4，PRD §3.9 交互细节；ARCH §9.2）：把方向专属 Chrome 的聊天页标签带到前台，不点击、不导航已有标签
  browser: {
    /** 登录 / 采集 / 另一次切换占着浏览器 → 409 `BROWSER_BUSY`；没有已登记实例或实例没有响应 → 409 `LOGIN_REQUIRED`；CDP 调用失败 → 502。 */
    focus: (projectId?: number) => request<BrowserFocusResult>(`/api/browser/focus${buildQuery({ project_id: projectId })}`, { method: 'POST' }),
  },

  /** 平台写尝试（M4）：`status` 缺省为全部；最近的在前，最多 50 条。 */
  attempts: {
    list: (projectId?: number, status?: AttemptStatus) =>
      request<{ items: WriteAttemptView[] }>(`/api/attempts${buildQuery({ project_id: projectId, status })}`).then((r) => r.items),
    /** 待核对补录（PRD F-09-09）：仅 `needs_manual_review` 可用；`verified` 已发送 / `not_sent` 未发送。 */
    resolve: (id: number, result: 'verified' | 'not_sent', projectId?: number) =>
      request<WriteAttemptView>(`/api/attempts/${id}/resolve${buildQuery({ project_id: projectId })}`, json({ result })),
  },

  // 只读页面探针（M4 开发期；ARCH §9.7）：仅开发构建的后端注册该路由（打包版 404）。绝不点击「立即沟通 / 发送 / 换微信」、绝不发送
  dev: {
    /** 需当前方向已登录（已登记 Chrome 实例）且 ChromeDriver 可用；浏览器忙 / 附加失败 → 409 / 503，不出半截报告。 */
    pageProbe: (body: PageProbeBody, projectId?: number) =>
      request<PageProbeReport>(`/api/dev/page-probe${buildQuery({ project_id: projectId })}`, json(body)),
  },

  // 模拟面试（M5，PRD §3.8；ARCH §9.2）：创建与完成只走 MCP 两段确认（对话页的确认卡片），REST 只读 + 放弃 + 快捷动作
  interviews: {
    /** 面试摘要（最新开始在前，≤ 100 条）；`job_id` / `status` 可选过滤；面试跨方向 404。 */
    list: (query: { job_id?: number; status?: InterviewStatus } = {}, projectId?: number) =>
      request<InterviewSummary[]>(`/api/interviews${buildQuery({ ...query, project_id: projectId })}`),
    get: (id: number, projectId?: number) => request<InterviewDetail>(`/api/interviews/${id}${buildQuery({ project_id: projectId })}`),
    /** 快捷动作（hint / next / skip / finish）：只向 Agent 发一条系统提示 → 最新摘要；409 `ACTION_DISABLED`（非进行中 / 绑定在别的 Pi 会话 / 还没有题目）/ `WRITE_IN_PROGRESS`。 */
    action: (id: number, kind: InterviewActionKind, projectId?: number) =>
      request<InterviewSummary>(`/api/interviews/${id}/action${buildQuery({ project_id: projectId })}`, json({ kind })),
    /** 放弃进行中的面试（active → aborted，问答保留）→ 最新摘要；非 active → 409 `ACTION_DISABLED`。 */
    abort: (id: number, projectId?: number) =>
      request<InterviewSummary>(`/api/interviews/${id}/abort${buildQuery({ project_id: projectId })}`, { method: 'POST' }),
    /** 把已完成面试报告里的简历建议转成一条 Agent 提示词（草案仍由 Agent 生成）→ `{ disposition }`；400 未完成 / 没有建议，503 Pi 不在当前方向。 */
    toSuggestions: (id: number, projectId?: number) =>
      request<{ disposition: string }>(`/api/interviews/${id}/to-suggestions${buildQuery({ project_id: projectId })}`, { method: 'POST' }),
  },
};
