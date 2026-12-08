// 与 Rust 后端的 REST / WS 契约（ARCH §9.2、§9.3）及 Pi 1.6 事件形状对应的类型。
// 字段以宽泛类型为主：后端新增字段不应导致渲染进程解析失败。

export type ThemeMode = 'light' | 'dark' | 'system';
export type Locale = 'zh-CN' | 'en';

/* ---------- 通用 ---------- */

export interface Envelope {
  seq: number;
  project_id?: number | null;
  kind: 'agent.event' | 'pi.state' | 'confirmation.created' | 'confirmation.resolved' | 'task.event' | 'conversation.update' | 'interview.update' | string;
  ts: string;
  payload: unknown;
}

/* ---------- Pi 快照（manager.rs PiSnapshot） ---------- */

export type PiStatus = 'idle' | 'spawning' | 'ready' | 'no_model' | 'streaming' | 'switching' | 'crashed' | 'stopping';

export interface PiModel {
  provider: string;
  id: string;
  name: string;
  api?: string;
  reasoning?: boolean;
  input?: string[];
  cost?: Record<string, number>;
  contextWindow?: number;
  maxTokens?: number;
}

export interface SessionInfo {
  id?: string;
  file?: string;
  name?: string;
}

export interface PiSnapshot {
  project_id?: number | null;
  status: PiStatus;
  model?: PiModel | null;
  session?: SessionInfo | null;
  is_streaming: boolean;
  health_tools?: number;
  error?: string | null;
  stderr_tail?: string[];
  /** 仅 `GET /api/agent/state` 的快照携带；WS 信封自带 seq。 */
  last_seq?: number;
  /** 服务端在订阅方落后时附加：`{lagged, hint: "resync"}`。 */
  lagged?: number;
  hint?: string;
}

export interface AgentStateResponse extends PiSnapshot {
  since: number;
  events: Envelope[];
  events_complete: boolean;
}

/* ---------- Pi 消息与事件（docs/json.md） ---------- */

export interface TextBlock {
  type: 'text';
  text: string;
}

export interface ThinkingBlock {
  type: 'thinking';
  thinking: string;
}

export interface ToolCallBlock {
  type: 'toolCall';
  id: string;
  name: string;
  arguments: Record<string, unknown>;
}

export type ContentBlock = TextBlock | ThinkingBlock | ToolCallBlock | { type: string; [key: string]: unknown };

export interface PiMessage {
  role: 'user' | 'assistant' | 'toolResult' | 'bashExecution' | 'custom' | string;
  content: string | ContentBlock[];
  timestamp?: number;
  stopReason?: string;
  usage?: Record<string, unknown>;
  errorMessage?: string;
  /** toolResult 消息 */
  toolCallId?: string;
  toolName?: string;
  isError?: boolean;
}

export interface AssistantMessageEvent {
  type: string;
  contentIndex?: number;
  delta?: string;
  content?: string;
  id?: string;
  toolName?: string;
  toolCall?: ToolCallBlock;
  reason?: string;
  error?: string;
}

/** UI 关心的 Pi 事件（docs/json.md）。联合里不放 `{type: string}` 兜底项——否则按 type 收窄失效；
 *  其余事件（turn_* / entry_* / …）运行时按 type 落到 switch default 分支忽略。 */
export type PiAgentEvent =
  | { type: 'agent_start' }
  | { type: 'agent_end'; willRetry?: boolean }
  | { type: 'agent_settled'; aborted?: boolean }
  | { type: 'auto_retry_start'; attempt: number; maxAttempts: number; delayMs: number; errorMessage: string }
  | { type: 'auto_retry_end'; success: boolean; attempt: number; finalError?: string }
  | { type: 'message_start'; message: PiMessage }
  | { type: 'message_update'; assistantMessageEvent: AssistantMessageEvent; usage?: Record<string, unknown> }
  | { type: 'message_end'; message: PiMessage }
  | { type: 'tool_execution_start'; toolCallId: string; toolName: string; args?: unknown }
  | { type: 'tool_execution_update'; toolCallId: string; toolName: string; args?: unknown; partialResult?: unknown }
  | { type: 'tool_execution_end'; toolCallId: string; toolName: string; result?: unknown; isError?: boolean; durationMs?: number };

/* ---------- MCP 信封与确认票据 ---------- */

/**
 * BossAgent MCP 信封（ARCH §9.4）：成功 `{ok:true,data}`；失败 `{ok:false,code,message,details}`；
 * 两阶段预览 `CONFIRMATION_REQUIRED` 的 `requiresConfirmation / confirmationId / preview` 在**顶层**（不在 details 里）。
 */
export interface ToolEnvelope {
  ok: boolean;
  code?: string;
  message?: string;
  requiresConfirmation?: boolean;
  confirmationId?: string;
  /** 确认票据来源；旧服务 / 未知值由调用方保守按 agent 处理。 */
  origin?: TicketOrigin | string;
  preview?: ConfirmationPreview;
  details?: {
    [key: string]: unknown;
  };
  data?: unknown;
}

export interface ConfirmationPreview {
  action: string;
  title: string;
  target: unknown;
  params: Record<string, unknown>;
  impact: string;
  warnings: string[];
  /** 逐项列表（岗位评估 / 档案项 / 建议 / 内容块等动作带）：每项是动作自己的对象，由确认卡片按动作解读。 */
  items?: unknown[];
}

export type TicketStatus = 'pending' | 'approved' | 'rejected' | 'consumed' | 'expired';
/** 票据签发入口；缺失或未知值不能当作 UI 票直接执行。 */
export type TicketOrigin = 'ui' | 'agent';

export interface Ticket {
  id: string;
  action: string;
  project_id: number;
  job_id: number | null;
  /** 服务端权威来源；旧快照可能缺失。 */
  origin?: TicketOrigin | string;
  status: TicketStatus;
  fingerprint: string;
  reject_reason: string | null;
  expires_at: string;
  preview: ConfirmationPreview;
}

export interface ConfirmationResolved {
  id: string;
  action: string;
  status: TicketStatus;
  result: string;
  reason: string | null;
  detail?: Record<string, unknown>;
}

/* ---------- 方向 / 会话 / 设置 ---------- */

export interface Project {
  id: number;
  name: string;
  workspace_dir: string;
  workspace_path: string;
  config: Record<string, unknown>;
  created_at: string;
  updated_at: string;
  is_current: boolean;
  agents_md?: string;
}

/** 方向采集配置（PRD F-02-02）：新建方向为 `{}`，缺省键由表单补默认值。 */
export interface CollectionConfig {
  keywords?: string[];
  /** 城市名 → BOSS 城市码。 */
  cities?: Record<string, number>;
  /** 键为 `position / jobType / salary / experience / degree / industry / scale / stage`，值为代码串（空串 = 不限）。 */
  filters?: Record<string, unknown>;
  limits?: { new_job_target?: number; max_jobs?: number; max_scrolls?: number };
  /** 最低月薪（K）；null / 0 = 不限。 */
  min_salary?: number | null;
  blacklist?: { keywords?: string[]; companies?: string[] };
  [key: string]: unknown;
}

/** 字段级校验错误（400 `VALIDATION` 的 `details.errors`）；`field` 为点路径，如 `keywords[2]`、`limits.max_jobs`。 */
export interface FieldError {
  field: string;
  message: string;
}

export interface AgentSessionItem {
  id: number;
  project_id: number;
  pi_session_id: string;
  title: string | null;
  created_at: string;
  last_active_at: string;
  is_current: boolean;
}

export interface AppSettings {
  'ui.locale'?: Locale;
  'ui.theme'?: ThemeMode;
  'pi.package_dir'?: string;
  [key: string]: unknown;
}

export interface AuditItem {
  id: number;
  ts: string;
  project_id: number | null;
  action: string;
  target: string | null;
  params_hash: string | null;
  result: string;
  detail: Record<string, unknown> | null;
}

/** 数据目录各路径（`GET /api/workspace/paths`，M6）：备份 = 关闭应用后整体复制 `home`；不含任何密钥。 */
export interface WorkspacePaths {
  home: string;
  db: string;
  projects: string;
  logs: string;
  agent_pi: string;
  resource_dir: string;
}

/* ---------- 模型配置 ---------- */

export interface ProviderModel {
  id: string;
  name?: string;
}

export interface ProviderView {
  id: string;
  name?: string;
  base_url?: string;
  api?: string;
  builtin: boolean;
  api_key_set: boolean;
  api_key_masked?: string;
  models: ProviderModel[];
}

export interface ProviderUpsertBody {
  api_key?: string;
  clear_api_key?: boolean;
  base_url?: string;
  api?: string;
  models?: ProviderModel[];
}

/* ---------- 从我的 Pi 配置导入（M6，ADR-031） ---------- */

/** 源目录：`~/.pi/agent`（default）或请求体指定的目录（custom）。 */
export type ImportSourceKind = 'default' | 'custom';

/** 源里凭据的形态：字面量 / `$NAME` 模板（导入时解析成字面量）/ `!command`（原样复制）/ OAuth 登录会话（不可导入）/ 没有。 */
export type ImportCredential = 'literal' | 'env' | 'command' | 'oauth' | 'none';

/** 不可导入的原因（后端 `agent::config_import::Refusal`）。 */
export type ImportRefusal = 'invalid_id' | 'invalid_node' | 'oauth_login' | 'builtin_no_key' | 'custom_no_node' | 'env_not_set';

export interface ImportCandidate {
  id: string;
  name?: string;
  base_url?: string;
  api?: string;
  builtin: boolean;
  /** 源节点里的模型对象（展示用，原样）。 */
  models: ProviderModel[];
  credential: ImportCredential;
  /** 打码后的 Key（`••••` + 末 4 位）；`command` / 未设置的环境变量 / 没有凭据时缺省。 */
  api_key_masked?: string;
  /** 自管 models.json 里已有同 id 的 provider（勾选即覆盖）。 */
  exists_here: boolean;
  importable: boolean;
  refusal?: ImportRefusal;
  /** `env_not_set` 时未设置的环境变量名。 */
  missing_env: string[];
}

export interface ImportPreview {
  source_dir: string;
  source_kind: ImportSourceKind;
  candidates: ImportCandidate[];
}

export interface ImportPick {
  id: string;
  /** 已存在时是否覆盖；false → 计为 skipped。 */
  overwrite?: boolean;
}

export interface ImportOutcome {
  imported: string[];
  overwritten: string[];
  skipped: string[];
}

export interface ModelsResponse {
  current: string | null;
  models: PiModel[];
}

/* ---------- 环境 / 健康 / 诊断 ---------- */

export interface EnvToolReport {
  found: boolean;
  version?: string;
  path?: string;
  hint?: string;
}

/** 采集 sidecar 的定位结果（M6 阶段 C）：随包 `worker.exe` 不需要本机 Python，脚本 `worker.py` 需要；定位规则同后端拉起 sidecar 的规则。 */
export interface EnvWorkerReport {
  found: boolean;
  /** `exe`（随包）/ `script`（源码脚本）；两者都没有时为 null。 */
  kind: 'exe' | 'script' | null;
  path?: string;
  hint?: string;
}

export interface EnvReport {
  checked_at: string;
  node: EnvToolReport;
  pi: EnvToolReport;
  python: EnvToolReport;
  /** 采集 sidecar；随包（`exe`）时本机 Python 不计入 `all_ok`。 */
  worker: EnvWorkerReport;
  chrome: EnvToolReport;
  /** M4：页面通道依赖的 ChromeDriver（设置 `chromedriver.path` → `<HOME>/driver` → PATH；大版本须与 Chrome 一致）。 */
  chromedriver: EnvToolReport;
  all_ok: boolean;
}

/** CDP 端口上的 Chrome 实例（端口空闲时 health.chrome 为 null；探测结果缓存 2 s）。 */
export interface ChromeHealth {
  port: number;
  /** `/json/version` 可用（Chrome DevTools）。 */
  reachable: boolean;
  /** 如 `Chrome/130.0.0.0`。 */
  browser?: string | null;
  pid: number | null;
  /** 仅当实例已登记且监听者就是登记的 pid 时有值。 */
  project_id: number | null;
  registered: boolean;
}

/** ChromeDriver 进程（M4，ARCH §9.7）：由本应用启停；`owned=false` 为启动时沿用的外部实例。 */
export interface ChromedriverHealth {
  running: boolean;
  pid: number | null;
  port: number | null;
  version: string | null;
  owned: boolean;
  /** 最近一次启动失败的原因。 */
  error?: string;
}

export interface HealthResponse {
  db: 'ok' | 'error';
  pi: { status: PiStatus; model: string | null; pid: number | null; version: string | null; protocol_errors: number };
  sidecar: { running: boolean; pid: number | null; started_at: string | null; exit: unknown; protocol_errors: number; stderr_tail: string[] };
  chrome: ChromeHealth | null;
  chromedriver: ChromedriverHealth;
  /** 平台写熔断镜像（`task.snapshot.breaker` 同一形态）；重启不会自动解除。 */
  breaker: BreakerSnapshot;
  /** `worker` 是采集 sidecar 的形态（`exe` 随包 / `script` 脚本 / `null` 未找到）。 */
  env: { node: string | null; pi: string | null; python: string | null; worker: 'exe' | 'script' | null; chrome: string | null; chromedriver: string | null };
}

/* ---------- 只读页面探针（M4 开发期，ARCH §9.7）：路由仅开发构建注册 ---------- */

export type ProbeFlow = 'greet' | 'message' | 'exchange';

/** 一步的结果；`data` 为页面脚本返回的诊断数据（候选选择器命中数、对齐标志、URL），主动跳过的步骤带 `data.skipped`。 */
export interface PageProbeStep {
  step: string;
  ok: boolean;
  /** `错误码：消息`。 */
  error?: string;
  data?: Record<string, unknown>;
  ms: number;
}

/** 探针报告：不含 Cookie 与消息正文（会话文本只上报长度）。 */
export interface PageProbeReport {
  flow: ProbeFlow;
  project_id: number;
  job_id: number;
  job_title: string;
  company: string;
  city: string;
  steps: PageProbeStep[];
  ok: boolean;
  /** 实际发生的点击次数（只可能是岗位卡片）。 */
  clicks: number;
  open_detail: boolean;
  started_at: string;
  finished_at: string;
  chromedriver: ChromedriverHealth;
}

export interface AgentDiagnostics {
  pid: number | null;
  version: string | null;
  protocol_errors: number;
  stderr_tail: string[];
  status: PiStatus;
  raw_state?: Record<string, unknown>;
}

/* ---------- 任务（登录 / 采集 / 断点续采）：ARCH §8.2、§9.2「任务」、§9.3 `/ws/tasks` ---------- */

export type TaskKind = 'login' | 'collection' | string;
export type TaskStatus = 'queued' | 'running' | 'stopping' | 'stopped' | 'done' | 'failed';

/** 采集进度（登录任务全为 0）：`collected / added` 沿用 sidecar 口径，`inserted / updated / rejected` 为入库结果。 */
export interface TaskProgress {
  keyword_index: number;
  keyword_total: number;
  city_index: number;
  city_total: number;
  collected: number;
  added: number;
  inserted: number;
  updated: number;
  rejected: number;
  scrolls: number;
}

/** 采集 / 断点续采任务的 `params`（`mode: "process_partial"` 为断点续采）；登录任务只有 `port / reuse_instance`。 */
export interface TaskParams {
  mode?: string;
  port?: number;
  reuse_instance?: boolean;
  keywords?: string[];
  cities?: string[];
  filters?: Record<string, unknown>;
  limits?: { new_job_target?: number; max_jobs?: number; max_scrolls?: number };
  existing_jobs?: number;
  file?: string;
  pending_details?: number;
  [key: string]: unknown;
}

/** 终态统计：采集含 `stopped / ingest`，断点续采另有 `partial_file / pending_details`，登录只有账号与 Cookie 到期（无 Cookie 值）。 */
export interface TaskStats {
  collected?: number;
  added?: number;
  detail_fetched?: number;
  stopped?: boolean;
  ingest?: { received?: number; accepted?: number; rejected?: number; inserted?: number; updated?: number; refreshed?: number };
  partial_file?: string | null;
  pending_details?: number | null;
  account_id?: number | null;
  cookie_names?: string[];
  cookie_expires_at?: string | null;
  [key: string]: unknown;
}

export interface TaskView {
  id: number;
  project_id: number;
  project_name: string;
  kind: TaskKind;
  status: TaskStatus;
  params: TaskParams;
  progress: TaskProgress;
  stats: TaskStats | null;
  /** 终态失败码：`TASK_ORPHANED · LOGIN_TIMEOUT · COOKIE_EXPIRED · VERIFY_PAGE · … · STOP_TIMEOUT`。 */
  error_code: string | null;
  error_message: string | null;
  /** 相对 HOME 的日志文件路径。 */
  log_path: string | null;
  started_at: string | null;
  finished_at: string | null;
}

export interface LogLine {
  /** 行号，任务内从 1 递增；补偿与 REST 增量都按它去重 / 续读。 */
  n: number;
  ts: string;
  level: string;
  message: string;
  keyword?: string | null;
  city?: string | null;
}

/** `/ws/tasks` 信封：`seq` 为全局任务序号（不与 Agent seq 混用）；全局事件（快照 / 锁释放）的 `task_id / project_id` 可为 null。 */
export interface TaskEnvelope {
  seq: number;
  task_id: number | null;
  project_id: number | null;
  kind: 'task.snapshot' | 'task.update' | 'task.log' | 'browser_lock.released' | 'attempt.update' | 'breaker.tripped' | 'breaker.reset' | string;
  /** 任务状态；`attempt.update` 时为平台写尝试状态（reserved / attempted / released / completed / needs_manual_review）。 */
  status: TaskStatus | null;
  ts: string;
  payload: unknown;
}

/** 首帧 / `Lagged` 时的快照；信封 `seq` = `latest_seq`。空闲时 `current` 为 null。 */
export interface TaskSnapshot {
  current: TaskView | null;
  latest_seq: number;
  /** 服务端当前方向的登录状态；未选择方向为 null。 */
  login_state: LoginStateView | null;
  /** 平台写熔断镜像（M4）；重同步的快照不带此字段时沿用已知的。 */
  breaker?: BreakerSnapshot;
  /** 正在执行的平台写（T1 之前为 `id: null` 的占位）；没有在途写为 null。 */
  active_attempt?: WriteAttemptView | null;
  /** 订阅方落后时附带：丢弃的事件数与 `hint: "resync"`。 */
  lagged?: number;
  hint?: string;
}

/** 本应用登记的 Chrome 实例（不含任何 Cookie）。 */
export interface BrowserView {
  port: number;
  pid: number;
  project_id: number;
  running: boolean;
}

export type LoginStatus = 'available' | 'refresh_recommended' | 'expired' | 'missing' | string;

/** 方向登录状态（PRD F-09-03）。 */
export interface LoginStateView {
  project_id: number;
  status: LoginStatus;
  account_id: number | null;
  account_bound: boolean;
  cookie_expires_at: string | null;
  cookie_in_memory: boolean;
  can_collect: boolean;
  message: string;
  browser: BrowserView | null;
}

export interface TaskCurrentResponse {
  task: TaskView | null;
  latest_seq: number;
  login_state: LoginStateView | null;
}

/** `events_complete=false`：更早事件已淘汰，须以 `current` + 日志接口校准（ARCH §9.3）。 */
export interface TaskEventsResponse {
  since: number;
  latest_seq: number;
  events: TaskEnvelope[];
  events_complete: boolean;
}

export interface TaskLogsResponse {
  task_id: number;
  lines: LogLine[];
  next_since: number;
  eof: boolean;
}

export interface StopOutcome {
  stopping: boolean;
  task: TaskView | null;
}

/* ---------- HR 会话 / 平台写 / 熔断（M4：PRD §3.9；ARCH §9.2、§9.3、§10.2、§11.6） ---------- */

/** 消息方向：incoming HR → 我 / outgoing 我 → HR。 */
export type ChatDirection = 'incoming' | 'outgoing' | string;
/** 消息来源：platform 平台同步落库 / agent_draft Agent 起草 / user 界面发起。 */
export type ChatSource = 'platform' | 'agent_draft' | 'user' | string;
/** 本方消息送达状态：pending 发送中 / message_verified 已核验 / already_sent 重复未发 / rejected 平台拒绝 / unverified 待核对 / not_sent 人工补录为未发送。 */
export type DeliveryState = 'pending' | 'message_verified' | 'already_sent' | 'rejected' | 'unverified' | 'not_sent' | string;
/** 换微信状态：none 未交换 / exchange_verified 已核验 / already_exchanged 之前已交换 / unverified 待核对 / failed 失败。 */
export type WechatExchangeState = 'none' | 'exchange_verified' | 'already_exchanged' | 'unverified' | 'failed' | string;

/** 一条聊天消息（`ChatMessageView`，内容已脱敏：联系方式 / 链接 / 微信号样式替换为占位符）。 */
export interface ChatMessageView {
  id: number;
  direction: ChatDirection;
  source: ChatSource;
  content: string;
  delivery_state: DeliveryState;
  sent_at: string | null;
}

/** 会话行（`ConversationView`）。 */
export interface ConversationView {
  id: number;
  project_id: number;
  job_id: number;
  job: JobBrief;
  hr_name: string | null;
  hr_title: string | null;
  greeting_sent_at: string | null;
  last_direction: ChatDirection | null;
  last_message_at: string | null;
  last_synced_at: string | null;
  unread_count: number;
  wechat_exchange_state: WechatExchangeState;
  wechat_exchanged_at: string | null;
}

/** 会话列表项 / 岗位详情 `related.conversation`：会话行 + 最新一条消息预览。 */
export interface ConversationSummary extends ConversationView {
  /** 最新一条有内容的消息（脱敏后）；没有消息为 null。 */
  last_message: string | null;
}

/** 会话详情（`GET /api/conversations/:id` / `GET /api/jobs/:id/conversation`）：会话行 + 最近消息（旧 → 新，≤ 50 条）。 */
export interface ConversationDetail extends ConversationView {
  messages: ChatMessageView[];
}

export interface ConversationPage {
  items: ConversationSummary[];
  page: number;
  total: number;
  has_more: boolean;
}

/** `POST /api/conversations/sync` 的结果。 */
export interface SyncReport {
  synced: number;
  created: number;
  histories: number;
  failed: number;
  /** 好友列表超过 5 页等：请对剩余岗位单独同步。 */
  truncated: boolean;
}

/** `GET /api/conversations/unread` 的条目（M6，PRD F-06）：只含未读 > 0 的岗位；读取这个列表不标记已读。 */
export interface ConversationUnread {
  job_id: number;
  unread_count: number;
  last_message_at: string | null;
}

/** 平台写动作（票据 `action` 同名）：send_greeting / send_message / exchange_wechat。 */
export type WriteAction = 'send_greeting' | 'send_message' | 'exchange_wechat' | string;
/** 通道：page 在可见浏览器里操作（需浏览器空闲）/ mqtt 不经浏览器。 */
export type WriteChannel = 'page' | 'mqtt' | string;
/** 尝试状态：reserved 已预占 / attempted 已过尝试点 / released 点前放弃 / completed 终态 / needs_manual_review 待核对。 */
export type AttemptStatus = 'reserved' | 'attempted' | 'released' | 'completed' | 'needs_manual_review' | string;
/** 尝试结论：verified 已核验 / already_greeted / already_exchanged / already_sent / unverified 未能核验 / rejected 平台拒绝 / not_sent 人工补录。 */
export type AttemptResult = 'verified' | 'already_greeted' | 'already_exchanged' | 'already_sent' | 'unverified' | 'rejected' | 'not_sent' | string;
/** 尝试点：greeting_click / greeting_publish / message_send_click / message_publish / exchange_click。 */
export type AttemptPoint = string;

/** 平台写预览里的目标（`WritePreview.target`）；`aligned=false` 表示岗位缺少 encrypt_job_id，发送后无法按好友列表核验。 */
export interface WriteTarget {
  job_id: number;
  company: string;
  title: string;
  boss_job_id: string;
  aligned: boolean;
}

/** 平台写的两阶段预览（§9.4 契约 + `channel`）：`params` 即进入票据指纹的规范化参数 `{job_id, channel, text?}`。 */
export interface WritePreview extends ConfirmationPreview {
  action: WriteAction;
  target: WriteTarget;
  params: { job_id: number; channel: WriteChannel; text?: string };
  channel: WriteChannel;
}

/** `POST /api/jobs/:id/{greeting,message,wechat}/preview` 的响应：出票或目标已达成（不出票）。 */
export type WritePreviewResponse =
  | { requires_confirmation: true; confirmation_id: string; origin: TicketOrigin; expires_at: string; preview: WritePreview }
  | { requires_confirmation: false; outcome: WriteOutcome };

/** 一次平台写尝试（`attempt.update` 的 payload、`GET /api/attempts` 的条目、`task.snapshot.active_attempt`）；不含正文与账号。 */
export interface WriteAttemptView {
  /** T1 之前的在途占位为 null。 */
  id: number | null;
  project_id: number;
  job_id: number;
  job_title: string;
  company: string;
  action: WriteAction;
  channel: WriteChannel;
  status: AttemptStatus;
  result: AttemptResult | null;
  attempt_point: AttemptPoint | null;
  error_code: string | null;
  reserved_at: string | null;
  attempted_at: string | null;
  finished_at: string | null;
}

/** `conversation.update` 的 payload（方向 Agent 总线）。 */
export interface ConversationUpdate {
  conversation_id: number;
  job_id: number;
  last_message_at: string | null;
  last_direction: ChatDirection | null;
  delivery_state: DeliveryState | null;
  wechat_exchange_state: WechatExchangeState;
}

/** 一次平台写的结论（REST 与 MCP 同一结构）：`already_*` 为点前判定（可能没有尝试行）；`unverified` / `rejected` 时看 `attempt.result` 与 `warnings`。 */
export interface WriteOutcome {
  /** already_greeted | already_exchanged | already_sent | greeting_verified | message_verified | exchange_verified | unverified | rejected */
  status: AttemptResult | string;
  /** 点前即判定目标已达成（没有尝试行）时为 null。 */
  attempt: WriteAttemptView | null;
  conversation: ConversationDetail | null;
  warnings: string[];
}

/** `POST /api/browser/focus` 的结果（「在浏览器中查看」）：是否新开了标签 + 带到前台的 URL（截断）；不含页面标题。 */
export interface BrowserFocusResult {
  /** 原来没有可带的标签，新开了聊天页。 */
  created: boolean;
  url: string;
}

/** 熔断 scope：send（招呼 / 消息）/ page_write（换微信 / 页面通道）。 */
export type BreakerScope = 'send' | 'page_write' | string;

export interface BreakerState {
  open: boolean;
  /** 触发原因；上次会话触发且未记录时为占位文案。 */
  reason: string | null;
  tripped_at: string | null;
}

/** 两个 scope 的镜像（health 与 `task.snapshot.breaker` 同一形态）。 */
export interface BreakerSnapshot {
  send: BreakerState;
  page_write: BreakerState;
}

/** `POST /api/settings/breaker/reset` → `{scope, was_open, breaker}`。 */
export interface BreakerResetResult {
  scope: BreakerScope;
  was_open: boolean;
  breaker: BreakerSnapshot;
}

/* ---------- 模拟面试（M5：PRD §3.8；ARCH §6.6、§7.10、§9.2、§9.3） ---------- */

/** 面试模式：comprehensive 综合面 / technical 技术面 / behavioral 行为面 / hr HR 面 / project_deep_dive 项目深挖。 */
export type InterviewMode = 'comprehensive' | 'technical' | 'behavioral' | 'hr' | 'project_deep_dive' | string;
/** 难度：auto 自适应 / basic 基础 / advanced 进阶 / pressure 压力面。 */
export type InterviewDifficulty = 'auto' | 'basic' | 'advanced' | 'pressure' | string;
/** active 进行中 / completed 已完成（带报告）/ aborted 已中止（问答保留、无报告）。 */
export type InterviewStatus = 'active' | 'completed' | 'aborted' | string;
/** 消息角色：interviewer 面试官（Agent）/ candidate 候选人 / system 界面发起的提示与跳过。 */
export type InterviewRole = 'interviewer' | 'candidate' | 'system' | string;
/** question 题 / answer 回答 / followup 追问 / hint 提示 / skip 跳过 / summary 面试官的普通发言与点评。 */
export type InterviewKind = 'question' | 'answer' | 'followup' | 'hint' | 'skip' | 'summary' | string;
/** 对话页快捷动作（`POST /api/interviews/:id/action`）：只向 Agent 发系统提示，面试保持 active。 */
export type InterviewActionKind = 'hint' | 'next' | 'skip' | 'finish';

/** 面试摘要（列表项 / `interview.update` 载荷 / 岗位 `related.interviews`）。 */
export interface InterviewSummary {
  id: number;
  project_id: number;
  job_id: number;
  job: JobBrief;
  mode: InterviewMode;
  difficulty: InterviewDifficulty | null;
  /** 计划题量（6 / 8 / 10）。 */
  question_target: number | null;
  status: InterviewStatus;
  /** 创建时绑定的 Pi 会话 id：问答捕获与快捷动作只认它。 */
  pi_session_id: string;
  /** 已问题数（`kind = question` 的去重题号数）。 */
  asked: number;
  /** 有回答行的题号数。 */
  answered: number;
  /** 用户主动请求提示的次数。 */
  hint_count: number;
  skip_count: number;
  /** 完成后的总分（20–100，服务端按方案权重计算）；未完成 / 已中止为 null。 */
  total_score: number | null;
  started_at: string;
  ended_at: string | null;
}

/** 方案里的评估维度；`weight` 合计 100。逐题主题 `outline` 只回给 Agent，不出 REST / 界面。 */
export interface InterviewDimension {
  key: string;
  name: string;
  weight: number;
}

export interface InterviewPlanView {
  dimensions: InterviewDimension[];
  based_on_resume: boolean;
}

/** 一条不足的证据：answer 回答原文（带 `quote`）/ profile 已确认档案项（带 `[P-n]` 引用）/ to_confirm 待确认。 */
export interface InterviewEvidence {
  source: 'answer' | 'profile' | 'to_confirm' | string;
  quote?: string;
  ref?: string;
}

export interface InterviewWeakness {
  point: string;
  evidence: InterviewEvidence[];
}

/** 一题的点评；跳过 / 未作答的题也有一份。 */
export interface InterviewQuestionReview {
  question_no: number;
  highlights: string[];
  weaknesses: InterviewWeakness[];
  reference_points: string[];
}

/** JD 对照：covered 已覆盖 / gap 缺口 / not_applicable 岗位不要求（带 `reason`）。 */
export interface InterviewJdGap {
  /** JD 原文（逐字）。 */
  jd_quote: string;
  status: 'covered' | 'gap' | 'not_applicable' | string;
  reason?: string;
}

/** 报告视图（已完成面试的 `report`）：规范化报告 + 服务端计算的总分 + Markdown 文件路径（相对 HOME）。 */
export interface InterviewReport {
  dimensions: { key: string; score: number; comment: string }[];
  questions: InterviewQuestionReview[];
  jd_gaps: InterviewJdGap[];
  improvements: string[];
  resume_suggestions: string[];
  total_score: number;
  file_path: string | null;
}

export interface InterviewMessage {
  id: number;
  role: InterviewRole;
  kind: InterviewKind;
  /** 首题提出之前的开场与总评为 0。 */
  question_no: number;
  content: string;
  created_at: string;
}

/** 面试详情（`GET /api/interviews/:id`）：摘要 + 方案视图 + 报告 + 问答记录。 */
export interface InterviewDetail extends InterviewSummary {
  plan: InterviewPlanView;
  report: InterviewReport | null;
  messages: InterviewMessage[];
}

/* ---------- 岗位库：ARCH §9.2「岗位」、PRD F-02-08 / F-06-01 / F-06-02 ---------- */

/** 公司信息（sidecar `brand`）：空串表示 BOSS 未给出。 */
export interface BrandInfo {
  industry?: string;
  scale?: string;
  stage?: string;
  [key: string]: unknown;
}

export interface HrInfo {
  name?: string;
  title?: string;
  [key: string]: unknown;
}

/** 粗评分解释（`CoarseScore::explain_json`）；门槛取值 `matched / near / risk / unknown`。 */
export interface CoarseReasons {
  version?: number;
  reasons?: string[];
  reason_codes?: string[];
  matched_terms?: string[];
  missing_terms?: string[];
  coverage?: number | null;
  salary?: string | null;
  experience?: string;
  required_years?: number | null;
  education?: string;
  required_education?: number | null;
}

/** 列表项（不含 JD）；对话 `search_jobs` 返回同一形状（AC-06-2）。 */
export interface JobCard {
  id: number;
  project_id: number;
  boss_job_id: string;
  encrypt_job_id: string | null;
  title: string;
  company: string;
  city: string;
  district: string;
  salary_text: string;
  /** 月薪均值（K）；面议为 null。 */
  salary_avg: number | null;
  salary_tier: string | null;
  experience: string;
  degree: string;
  skills: string[];
  brand: BrandInfo | null;
  hr: HrInfo | null;
  url: string;
  security_id: string;
  coarse_score: number | null;
  coarse_confidence: string | null;
  fit_level: string | null;
  coarse_reasons: CoarseReasons | null;
  live_status: string;
  is_new: boolean;
  first_seen_at: string | null;
  last_seen_at: string | null;
  similarity_key: string | null;
}

/** M3–M5：候选人记录、定制简历摘要、面试摘要与 HR 会话摘要。 */
export interface JobRelated {
  candidate: CandidateRecord | null;
  /** 该岗位的定制简历摘要（最近的在前）。 */
  resumes: TailoredSummary[];
  /** 该岗位的面试摘要（M5，最近的在前，≤ 20 条）。 */
  interviews: InterviewSummary[];
  /** 该岗位与 HR 的会话摘要（M4，内容已脱敏）；平台上还没有会话为 null。 */
  conversation: ConversationSummary | null;
}

/** 详情 = 列表项 + JD + 福利 + 关联 + Agent 评估；读取即清零 `is_new`（PRD F-02-06）。 */
export interface JobDetail extends JobCard {
  description: string;
  welfare: string[];
  related: JobRelated;
  /** Agent 匹配分析（PRD F-05-04）；未评估 → null。 */
  agent_assessment: AgentAssessment | null;
}

export interface JobList {
  items: JobCard[];
  /** 不透明游标 `<sort>|<key>|<id>`；换排序必须从头翻。 */
  next_cursor: string | null;
  total: number;
}

export interface FilterOption {
  /** 空串表示「不限」。 */
  value: string;
  label: string;
  group?: string;
}

/** `GET /api/jobs/filters/meta`：永远 200（在线失败回退内置表）。 */
export interface JobsFilterMeta {
  fields: Record<string, { label: string; options: FilterOption[] }>;
  cities: { code: number; name: string }[];
  source: string;
  fetched_at: string | null;
  cached: boolean;
  stale: boolean;
}

/* ---------- 简历 / 档案 / 候选：ARCH §9.2、§10.7；PRD F-03 / F-05 ---------- */

/** 简历版本（`ResumeView`）：`file_path` 相对 HOME，界面只用 `file_name` 展示。 */
export interface ResumeView {
  id: number;
  project_id: number;
  version: number;
  /** `md` / `txt` / `pdf` / `docx`。 */
  format: string;
  file_name: string;
  file_path: string;
  /** 提取文本的非空白字符数。 */
  text_chars: number;
  /** 没有文本层（扫描件 / 空文档）：无法抽取档案项，需上传文本版。 */
  needs_ocr: boolean;
  revision: number;
  created_at: string;
}

/** `GET /api/resumes/:id/text`：`text` ≤ 200 KB（超出按字符边界截断），`chars` 为完整文本的字符数。 */
export interface ResumeText {
  text: string;
  chars: number;
  truncated: boolean;
}

/** 8 类：basic_info skill experience project education cert achievement summary。 */
export type ProfileKind = 'basic_info' | 'skill' | 'experience' | 'project' | 'education' | 'cert' | 'achievement' | 'summary' | string;
export type ProfileStatus = 'pending' | 'confirmed' | 'rejected';
/** 简历解析（仅 MCP 写入）/ 手动录入 / 对话中用户确认。 */
export type ProfileSource = 'resume' | 'manual' | 'conversation' | string;

/** 档案项（`ProfileItemView`，REST / MCP 共用）；`ref` 形如 `[P-12]`。 */
export interface ProfileItem {
  id: number;
  ref: string;
  project_id: number;
  resume_id: number | null;
  resume_version: number | null;
  kind: ProfileKind;
  label: string;
  detail: Record<string, unknown>;
  /** 仅 skill 可设：了解 / 熟悉 / 掌握 / 熟练 / 精通。 */
  proficiency: string | null;
  source: ProfileSource;
  source_quote: string | null;
  /** 简历项 `{resume_id, version, start, end}`（偏移为原文字节偏移）；手动项 `{by:"user", at}`；对话项 `{pi_session_id, message_id}`；可有 `merged_from` / `split_from`。 */
  source_ref: Record<string, unknown> | null;
  status: ProfileStatus;
  created_at: string;
  updated_at: string;
}

export interface ProfileCounts {
  pending: number;
  confirmed: number;
  rejected: number;
}

export interface ProfilePage {
  items: ProfileItem[];
  /** 游标 `<kind>|<id>`，更换筛选须从头翻。 */
  next_cursor: string | null;
  counts: ProfileCounts;
}

/** `GET /api/profile/summary`：只由已确认项生成；没有已确认项 → null。 */
export interface ProfileSummaryView {
  counts: ProfileCounts;
  skills: string[];
  years: number | null;
  education: { level: number; label: string } | null;
  source_item_ids: number[];
}

export type CandidateStatus = 'new' | 'triaging' | 'shortlisted' | 'applied' | 'interviewing' | 'closed' | 'skipped' | string;

/** 候选人记录（岗位详情 `related.candidate`）。 */
export interface CandidateRecord {
  status: CandidateStatus;
  note: string | null;
  created_at: string;
  updated_at: string;
}

export type CandidateCard = JobCard & CandidateRecord;

export interface CandidatePage {
  items: CandidateCard[];
  next_cursor: string | null;
  total: number;
}

/** Agent 匹配分析（PRD F-05-02 / F-05-04）：verdict recommend 推荐 / review 可看 / skip 不建议。 */
export interface AgentAssessment {
  verdict: string;
  /** 引用的已确认档案项 `[P-n]`。 */
  covered: string[];
  to_confirm: string[];
  gaps: string[];
  risks: string[];
  reasons: string[];
  model: string | null;
  assessed_at: string;
}

/* ---------- 建议审阅（PRD F-07-01 / F-07-02 / F-07-03；ARCH §9.2、§10.5） ---------- */

/** 建议 / 定制简历关联的岗位卡片（`JobBrief`，不含 JD）。 */
export interface JobBrief {
  id: number;
  title: string;
  company: string;
  city: string;
  salary_text: string;
}

/** 一条 JD 要求：`text` 为概括，`quote` 为 JD 原文（逐字，可空）。 */
export interface JdRequirement {
  text: string;
  quote: string;
}

/** JD 拆解三档。 */
export interface JdRequirements {
  required: JdRequirement[];
  preferred: JdRequirement[];
  nice_to_have: JdRequirement[];
}

/** rewrite 改写 / emphasize 强调 / add 补充 / needs_confirmation 待确认。 */
export type SuggestionAction = 'rewrite' | 'emphasize' | 'add' | 'needs_confirmation' | string;
/** safe 有已确认档案支撑 / needs_confirmation 待确认 / avoid 不得进正文。 */
export type SuggestionRisk = 'safe' | 'needs_confirmation' | 'avoid' | string;
/** pending 待定 / approved 已接受 / rejected 已拒绝。 */
export type SuggestionDecision = 'pending' | 'approved' | 'rejected' | string;

/** 一条建议（`ItemView`）：Agent 原文 + 审阅层 + 生效值；`ref` 形如 `S3`。 */
export interface SuggestionItem {
  /** 版本内稳定的编号（界面 `S<n>`）；重新生成后重新分配。 */
  suggestion_item_id: number;
  ref: string;
  action: SuggestionAction;
  /** rewrite / emphasize 时的简历原文。 */
  original: string;
  suggestion: string;
  /** 对应的 JD 原文（逐字）。 */
  jd_quote: string;
  /** 生效绑定的档案项 id 与 `[P-n]` 引用（重新绑定后的，否则 Agent 的）。 */
  profile_item_ids: number[];
  profile_refs: string[];
  /** 生效风险：重新绑定后的评估 ?? Agent 给出的风险。 */
  risk: SuggestionRisk;
  decision: SuggestionDecision;
  edited_text: string | null;
  /** `edited_text ?? suggestion`：进入定制简历的文本必须与它逐字相同。 */
  effective_text: string;
  /** 评估有效（文本未在评估后改动）、风险为 safe 且有绑定；绑定是否仍已确认在保存时复核。 */
  approvable: boolean;
}

export interface SuggestionCounts {
  total: number;
  approved: number;
  rejected: number;
  pending: number;
  safe: number;
  needs_confirmation: number;
  avoid: number;
}

/** `GET /api/suggestions` 列表项（不含条目正文）；审阅决定不改 `revision`，重新生成才递增。 */
export interface SuggestionSummary {
  id: number;
  project_id: number;
  job_id: number;
  job: JobBrief;
  revision: number;
  /** draft（一条都没审）/ reviewed。 */
  status: string;
  counts: SuggestionCounts;
  updated_at: string;
}

export interface SuggestionView extends SuggestionSummary {
  jd_requirements: JdRequirements;
  items: SuggestionItem[];
  created_at: string;
}

/** `PUT /api/suggestions/:id/decisions` 的一条：省略 `edited_text` 表示清除已保存的编辑。 */
export interface DecisionInput {
  item_id: number;
  decision: SuggestionDecision;
  edited_text?: string;
}

/* ---------- 定制简历（PRD F-07-04 / F-07-05；ARCH §9.2、§10.6）：每条事实都能追溯到已确认档案项或已批准建议 ---------- */

/** experience / project / achievement / skill / education / cert / basic_info 为事实型（须绑定已确认档案项）；heading / text / layout 为非事实型。 */
export type BlockKind = 'experience' | 'project' | 'achievement' | 'skill' | 'education' | 'cert' | 'basic_info' | 'heading' | 'text' | 'layout' | string;

/** `BlockView`：一块内容。档案绑定块带 `profile_refs`，建议来源块带 `suggestion_item_id` 与 `source_ref`（`S<n>`）。 */
export interface BlockView {
  /** `^[A-Za-z0-9_-]{1,40}$`，一份简历内唯一；改内容时保持不变（未改动的块保存时不再校验证据）。 */
  block_id: string;
  kind: BlockKind;
  text: string;
  profile_item_ids: number[];
  profile_refs: string[];
  suggestion_item_id: number | null;
  source_ref: string | null;
  content_hash: string;
}

/** `GET /api/tailored` 列表项（不含内容块）；最近的在前。 */
export interface TailoredSummary {
  id: number;
  project_id: number;
  job_id: number;
  job: JobBrief;
  suggestion_id: number;
  revision: number;
  block_count: number;
  file_name: string;
  updated_at: string;
}

export interface TailoredView extends TailoredSummary {
  suggestion_revision: number;
  blocks: BlockView[];
  /** 服务端按内容块渲染的 Markdown（与文件内容一致）。 */
  content_md: string;
  /** 相对 BOSSAGENT_HOME 的路径（`/` 分隔），形如 `<workspace_dir>/tailored/<file_name>`；文件丢失时为 null。 */
  file_path: string | null;
  /** 保存时冻结的证据快照（档案项 / 建议条目 / 块 → 绑定）。 */
  evidence_snapshot: unknown;
  created_at: string;
}

/** `PUT /api/tailored/:id` 的一块：省略 `profile_item_ids` = 没有绑定，省略 `suggestion_item_id` = 档案绑定块 / 非事实型块。 */
export interface ContentBlockInput {
  block_id: string;
  kind: BlockKind;
  text: string;
  profile_item_ids?: number[];
  suggestion_item_id?: number;
}

/* ---------- 桌面桥接（preload.cjs） ---------- */

export interface DesktopSettings {
  supported: boolean;
  openAtLogin: boolean;
  startMinimized: boolean;
  keepRunningInTray: boolean;
}
