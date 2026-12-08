// 平台写（M4，PRD §3.9；ARCH §10.2、§11.5）的纯函数：动作识别、缺省通道、外发文本校验（与后端
// zhipin::mask::validate_outgoing 同口径，只用于即时反馈——服务端校验才是权威）、尝试 / 送达 / 换微信状态的文案键与色调。
// 这里不发请求；REST / WS 形态见 types.ts。

import { ApiError, errorMessage, type WritePathAction } from '../api';
import type { TranslateFn } from '../agent/ready';
import type { AttemptResult, AttemptStatus, BreakerScope, BreakerSnapshot, BreakerState, ConfirmationPreview, Ticket, TicketOrigin, WechatExchangeState, WriteAction, WriteAttemptView, WriteChannel } from '../types';
import { isRecord } from '../util';

export const MAX_MESSAGE_CHARS = 200;

const WRITE_ACTIONS: readonly string[] = ['send_greeting', 'send_message', 'exchange_wechat'];

/** 票据 / 尝试的 `action` 是否为平台写动作（send_greeting / send_message / exchange_wechat）。 */
export function isPlatformWriteAction(action: string | null | undefined): action is WriteAction {
  return action !== null && action !== undefined && WRITE_ACTIONS.includes(action);
}

/** REST 路径段（`exchange_wechat` 的路径段是 `wechat`）；非平台写动作 → null。 */
export function writePathAction(action: string): WritePathAction | null {
  switch (action) {
    case 'send_greeting':
      return 'greeting';
    case 'send_message':
      return 'message';
    case 'exchange_wechat':
      return 'wechat';
    default:
      return null;
  }
}

/** REST 路径段 → 票据动作名。 */
export const WRITE_ACTION_BY_PATH: Record<WritePathAction, WriteAction> = { greeting: 'send_greeting', message: 'send_message', wechat: 'exchange_wechat' };

/** 与后端 `WriteArgs::parse` 一致：招呼 / 换微信缺省 page（换微信只有 page），消息缺省 mqtt。 */
export function defaultChannel(action: WriteAction): WriteChannel {
  return action === 'send_message' ? 'mqtt' : 'page';
}

export interface WriteTargetView {
  company: string;
  title: string;
  /** 岗位带平台 `encrypt_job_id`：发送后能按好友列表 / 历史核验；否则只能进入待核对。 */
  aligned: boolean;
}

/** 预览契约里的 `target {job_id, company, title, boss_job_id, aligned}`；形状不符 → null。 */
export function parseWriteTarget(target: unknown): WriteTargetView | null {
  if (!isRecord(target)) return null;
  return {
    company: typeof target.company === 'string' ? target.company : '',
    title: typeof target.title === 'string' ? target.title : '',
    aligned: target.aligned === true,
  };
}

/** 只有 send_message 的文本可在卡片里编辑后重新预览；招呼是平台固定话术，换微信无文本。 */
export function canEditTicket(ticket: Pick<Ticket, 'action'>): boolean {
  return ticket.action === 'send_message';
}

/** 票据预览里的消息全文（只有 send_message 有）。 */
export function ticketText(ticket: Pick<Ticket, 'action' | 'preview'>): string | null {
  if (ticket.action !== 'send_message') return null;
  const text = ticket.preview.params.text;
  return typeof text === 'string' ? text : null;
}

/** 票据预览里的通道（进入指纹，执行时必须原样重传）；旧预览没有 `channel` 字段 → 按动作缺省。 */
export function ticketChannel(ticket: Pick<Ticket, 'action' | 'preview'>): WriteChannel {
  const channel = 'channel' in ticket.preview ? ticket.preview.channel : undefined;
  return typeof channel === 'string' ? channel : defaultChannel(ticket.action as WriteAction);
}

/** 服务端票据来源是执行路径的唯一权威；旧数据 / 未知值保守按 Agent 处理。 */
export function ticketOrigin(ticket: Pick<Ticket, 'origin'>): TicketOrigin {
  return ticket.origin === 'ui' ? 'ui' : 'agent';
}

/** 尝试是否仍在途（T1 预占到终态之前）：用于「正在执行」监督横幅。 */
export function isAttemptInFlight(status: AttemptStatus | null | undefined): boolean {
  return status === 'reserved' || status === 'attempted';
}

/** 这条平台写是否在可见浏览器里执行（页面通道）：卡片与「正在执行」横幅据此显示「在浏览器中查看」。 */
export function runsInBrowser(channel: string | null | undefined): boolean {
  return channel === 'page';
}

/** 「公司 · 职位」（岗位已删除时标题是占位文案，此时不拼公司）。 */
export function attemptTarget(attempt: Pick<WriteAttemptView, 'company' | 'job_title'>): string {
  return attempt.company ? `${attempt.company} · ${attempt.job_title}` : attempt.job_title;
}

export type Tone = 'ok' | 'warn' | 'bad' | 'accent' | 'muted';

/** 徽标配色（ok 绿 / warn 黄 / bad 红 / accent 蓝 / muted 灰）。 */
export const TONE_BADGE: Record<Tone, string> = {
  ok: 'bg-ok-soft text-ok',
  warn: 'bg-warn-soft text-warn',
  bad: 'bg-bad-soft text-bad',
  accent: 'bg-accent-soft text-accent',
  muted: 'bg-raised text-ink-3 border border-border',
};

/** 横幅配色（与徽标同一色调语义）。 */
export const TONE_BANNER: Record<Tone, string> = {
  ok: 'border-ok/40 bg-ok-soft',
  warn: 'border-warn/40 bg-warn-soft',
  bad: 'border-bad/40 bg-bad-soft',
  accent: 'border-accent/40 bg-accent-soft/40',
  muted: 'border-border bg-panel',
};

/** 本方消息送达状态色调：发送中蓝；已核验绿；重复未发蓝；拒绝红；待核对 / 未发送黄。 */
export function deliveryTone(state: string | null | undefined): Tone {
  switch (state) {
    case 'message_verified':
      return 'ok';
    case 'pending':
    case 'already_sent':
      return 'accent';
    case 'rejected':
      return 'bad';
    case 'unverified':
    case 'not_sent':
      return 'warn';
    default:
      return 'muted';
  }
}

/** 换微信状态色调：已交换绿；之前已交换蓝；待核对黄；失败红；未交换灰。 */
export function exchangeTone(state: WechatExchangeState | null | undefined): Tone {
  switch (state) {
    case 'exchange_verified':
      return 'ok';
    case 'already_exchanged':
      return 'accent';
    case 'unverified':
      return 'warn';
    case 'failed':
      return 'bad';
    default:
      return 'muted';
  }
}

/** 尝试状态色调：在途蓝；released 灰；completed 绿；needs_manual_review 黄。 */
export function attemptStatusTone(status: AttemptStatus | null | undefined): Tone {
  switch (status) {
    case 'reserved':
    case 'attempted':
      return 'accent';
    case 'completed':
      return 'ok';
    case 'needs_manual_review':
      return 'warn';
    default:
      return 'muted';
  }
}

/** 结论色调：verified 绿；already_* 蓝（未重复发送）；unverified / not_sent 黄；rejected 红。 */
export function attemptResultTone(result: AttemptResult | null | undefined): Tone {
  switch (result) {
    case 'verified':
      return 'ok';
    case 'already_greeted':
    case 'already_exchanged':
    case 'already_sent':
      return 'accent';
    case 'unverified':
    case 'not_sent':
      return 'warn';
    case 'rejected':
      return 'bad';
    default:
      return 'muted';
  }
}

const KNOWN_DELIVERY = ['pending', 'message_verified', 'already_sent', 'rejected', 'unverified', 'not_sent'];
const KNOWN_EXCHANGE = ['none', 'exchange_verified', 'already_exchanged', 'unverified', 'failed'];

export function deliveryLabelKey(state: string | null | undefined): string {
  return state && KNOWN_DELIVERY.includes(state) ? `write.delivery.${state}` : 'write.delivery.unknown';
}

export function exchangeLabelKey(state: WechatExchangeState | null | undefined): string {
  return state && KNOWN_EXCHANGE.includes(state) ? `write.exchange.${state}` : 'write.exchange.none';
}

export function actionLabelKey(action: string): string {
  return isPlatformWriteAction(action) ? `write.action.${action}` : 'write.action.unknown';
}

export function channelLabelKey(channel: string | null | undefined): string {
  return channel === 'page' || channel === 'mqtt' ? `write.channel.${channel}` : 'write.channel.unknown';
}

export function breakerLabelKey(scope: BreakerScope): string {
  return scope === 'page_write' ? 'breaker.scope.page_write' : 'breaker.scope.send';
}

/** 当前处于打开状态的 scope（按 send、page_write 的顺序）。 */
export function openBreakerScopes(snapshot: BreakerSnapshot | null | undefined): BreakerScope[] {
  if (!snapshot) return [];
  const scopes: BreakerScope[] = [];
  if (snapshot.send?.open) scopes.push('send');
  if (snapshot.page_write?.open) scopes.push('page_write');
  return scopes;
}

/** 熔断原因词汇（ARCH §9.2；来源 `backend/src/messaging`）。`publish_rejected` 带 `:<平台业务码>` 后缀。 */
export type BreakerReasonKind = 'verify_page' | 'page_identity_mismatch' | 'account_mismatch' | 'publish_rejected';

const PLAIN_BREAKER_REASONS: readonly BreakerReasonKind[] = ['verify_page', 'page_identity_mismatch', 'account_mismatch'];
const PUBLISH_REJECTED_PREFIX = 'publish_rejected:';

/** 原因串 → 词汇；未记录或词汇外（含上次会话的占位文案）返回 null，界面回退显示原文。 */
export function breakerReasonKind(reason: string | null | undefined): BreakerReasonKind | null {
  if (!reason) return null;
  if (PLAIN_BREAKER_REASONS.includes(reason as BreakerReasonKind)) return reason as BreakerReasonKind;
  return reason.startsWith(PUBLISH_REJECTED_PREFIX) && reason.length > PUBLISH_REJECTED_PREFIX.length ? 'publish_rejected' : null;
}

/** 原因文案键；词汇外返回 null（调用方显示原文）。 */
export function breakerReasonKey(reason: string | null | undefined): string | null {
  const kind = breakerReasonKind(reason);
  return kind ? `breaker.reasonKind.${kind}` : null;
}

/** 原因文案的占位参数：`publish_rejected:<code>` 带平台业务码，其余为空。 */
export function breakerReasonParam(reason: string | null | undefined): Record<string, string> {
  return breakerReasonKind(reason) === 'publish_rejected' ? { code: reason!.slice(PUBLISH_REJECTED_PREFIX.length) } : {};
}

/** 熔断状态的展示原因：词汇内本地化，其余（含上次会话的占位文案）显示原文；未记录返回 null。 */
export function breakerReasonText(t: TranslateFn, state: Pick<BreakerState, 'reason'> | null | undefined): string | null {
  const key = breakerReasonKey(state?.reason);
  if (key) return t(key, breakerReasonParam(state?.reason));
  return state?.reason ?? null;
}

/** 该 scope 打开时的影响说明文案键（`check_scopes`：send 拦两条通道的招呼 / 消息；page_write 拦页面通道的一切）。 */
export function breakerEffectKey(scope: BreakerScope): string {
  return scope === 'page_write' ? 'breaker.effect.page_write' : 'breaker.effect.send';
}

const ATTEMPT_STATUSES = ['reserved', 'attempted', 'released', 'completed', 'needs_manual_review'];
const OUTCOME_STATUSES = [
  'already_greeted',
  'already_exchanged',
  'already_sent',
  'greeting_verified',
  'message_verified',
  'exchange_verified',
  'unverified',
  'rejected',
];

export function attemptStatusLabelKey(status: AttemptStatus | null | undefined): string {
  return status && ATTEMPT_STATUSES.includes(status) ? `write.attemptStatus.${status}` : 'write.attemptStatus.unknown';
}

/** 结论（`WriteOutcome.status`）文案键。 */
export function outcomeLabelKey(status: string | null | undefined): string {
  return status && OUTCOME_STATUSES.includes(status) ? `write.status.${status}` : 'write.status.unknown';
}

/** 结论色调：已核验绿；already_* 蓝（未重复发送）；unverified 黄（待核对）；rejected 红（已熔断）。 */
export function outcomeTone(status: string | null | undefined): Tone {
  switch (status) {
    case 'greeting_verified':
    case 'message_verified':
    case 'exchange_verified':
      return 'ok';
    case 'already_greeted':
    case 'already_exchanged':
    case 'already_sent':
      return 'accent';
    case 'rejected':
      return 'bad';
    case 'unverified':
      return 'warn';
    default:
      return 'muted';
  }
}

/** 界面发起的平台写票据参数（App 级登记，ADR-015）：批准后界面直接调 execute，并原样重传这些参数（指纹校验）。 */
export interface UiWriteArgs {
  action: WriteAction;
  jobId: number;
  channel: WriteChannel;
  /** 仅 send_message。 */
  text?: string;
}

/** 首次 REST 预览与票据水合共用：只有 send_message 提取正文，招呼的固定 text 不进入 UI 执行参数。 */
export function uiWriteArgsFromPreview(action: WriteAction, jobId: number, preview: ConfirmationPreview): UiWriteArgs | null {
  if (!isPlatformWriteAction(action)) return null;
  const args: UiWriteArgs = { action, jobId, channel: ticketChannel({ action, preview }) };
  if (action === 'send_message') {
    const text = preview.params.text;
    if (typeof text === 'string') args.text = text;
  }
  return args;
}

/** 从票据里取回执行所需的参数（`preview.params` 即进入指纹的规范化参数）；不是平台写票据 → null。 */
export function uiWriteArgsFromTicket(ticket: Ticket): UiWriteArgs | null {
  if (ticket.job_id === null) return null;
  return uiWriteArgsFromPreview(ticket.action, ticket.job_id, ticket.preview);
}

/** 执行体：`{confirmation_id, channel, text?}`（与预览完全一致的参数）；非消息动作防御性剔除 text。 */
export function writeExecuteBody(ticketId: string, args: UiWriteArgs): { confirmation_id: string; channel: WriteChannel; text?: string } {
  const body: { confirmation_id: string; channel: WriteChannel; text?: string } = { confirmation_id: ticketId, channel: args.channel };
  if (args.action === 'send_message' && args.text !== undefined) body.text = args.text;
  return body;
}

const WRITE_ERROR_CODES = [
  'BREAKER_OPEN',
  'THROTTLED',
  'DAILY_LIMIT',
  'BROWSER_BUSY',
  'CHROMEDRIVER_UNAVAILABLE',
  'LOGIN_REQUIRED',
  'COOKIE_NOT_READY',
  'BOSS_ACCOUNT_MISMATCH',
  'CONVERSATION_NOT_FOUND',
  'JOB_CLOSED',
  'WRITE_IN_PROGRESS',
  'PLATFORM_UNAVAILABLE',
  'PLATFORM_REJECTED',
  'ACTION_DISABLED',
  'VERIFY_PAGE',
  'COOKIE_EXPIRED',
];

/** 平台写错误码 → 「怎么办」文案键；没有专门提示的错误只显示服务端消息。 */
export function writeErrorKey(code: string): string | null {
  return WRITE_ERROR_CODES.includes(code) ? `write.error.${code}` : null;
}

/** 要去设置页处理的错误：熔断解除 / 重新登录 / ChromeDriver 环境。 */
export function needsSettings(code: string): boolean {
  return ['BREAKER_OPEN', 'CHROMEDRIVER_UNAVAILABLE', 'LOGIN_REQUIRED', 'COOKIE_NOT_READY'].includes(code);
}

/** 平台写失败的展示文本：服务端消息 +（有专门提示时）一句「怎么办」。 */
export function writeErrorText(error: unknown, t: TranslateFn): string {
  const message = errorMessage(error);
  const code = error instanceof ApiError ? error.code : '';
  const hint = code ? writeErrorKey(code) : null;
  return hint ? `${message}（${t(hint)}）` : message;
}

/* ---------- 外发文本校验（与后端 zhipin::mask 同规则；服务端为权威） ---------- */

export type SensitiveKind = 'phone' | 'email' | 'url' | 'domain' | 'link' | 'wechat';
export type OutgoingIssue = 'empty' | 'too_long' | 'multiline' | 'control' | SensitiveKind;
export type OutgoingValidation = { ok: true; text: string } | { ok: false; issue: OutgoingIssue };

const SENSITIVE_KINDS: readonly string[] = ['phone', 'email', 'url', 'domain', 'link', 'wechat'];
export function isSensitiveKind(value: OutgoingIssue): value is SensitiveKind {
  return SENSITIVE_KINDS.includes(value);
}

const URL_CHARS = "-._~:/?#[]@!$&'()*+,;=%";
const LOCAL_CHARS = '._%+-';
const ID_CHARS = '-_';
const SCHEMES = ['http://', 'https://', 'ftp://'];
/** ASCII 关键字不区分大小写且要求词首。 */
const WECHAT_KEYWORDS = ['微信', 'weixin', 'v信', '薇信', '威信', 'wx', 'vx'];
const WECHAT_GAP_CHARS = 6;
const WECHAT_ID_MIN = 6;
const WECHAT_ID_MAX = 20;
/** 常见顶级域（与后端一致；不含 js / ts 之类的技术缩写，避免把 Node.js 当成域名）。 */
const TLDS = new Set([
  'aero', 'ai', 'app', 'asia', 'at', 'au', 'be', 'biz', 'br', 'ca', 'cat', 'cc', 'cf', 'cl', 'club', 'cn', 'co', 'com', 'coop', 'cz', 'de', 'dev', 'dk', 'edu', 'es',
  'eu', 'fi', 'fm', 'fr', 'ga', 'gg', 'gov', 'gq', 'hk', 'hu', 'id', 'ie', 'il', 'in', 'info', 'int', 'io', 'ir', 'it', 'jobs', 'jp', 'kr', 'link', 'me', 'ml', 'mobi',
  'mx', 'my', 'name', 'net', 'nl', 'no', 'nz', 'online', 'org', 'ph', 'pl', 'pro', 'pt', 'pw', 'ro', 'ru', 'sa', 'se', 'sg', 'shop', 'site', 'so', 'tel', 'th', 'tk',
  'to', 'top', 'travel', 'tv', 'tw', 'uk', 'us', 'vip', 'vn', 'work', 'xyz', 'za',
]);

const isAlnum = (ch: string | undefined): boolean => ch !== undefined && /[A-Za-z0-9]/.test(ch);
const isDigit = (ch: string | undefined): boolean => ch !== undefined && ch >= '0' && ch <= '9';
const isAlpha = (ch: string | undefined): boolean => ch !== undefined && /[A-Za-z]/.test(ch);
const includes = (set: string, ch: string | undefined): boolean => ch !== undefined && set.includes(ch);

/** 外发文本校验：通过则返回去除首尾空白后的文本（服务端同样会 trim 后入指纹）。 */
export function validateOutgoing(raw: string): OutgoingValidation {
  const text = raw.trim();
  const count = Array.from(text).length;
  if (count === 0) return { ok: false, issue: 'empty' };
  if (count > MAX_MESSAGE_CHARS) return { ok: false, issue: 'too_long' };
  if (text.includes('\n') || text.includes('\r')) return { ok: false, issue: 'multiline' };
  for (const ch of text) {
    if (isControlChar(ch)) return { ok: false, issue: 'control' };
  }
  const found = findSensitive(text);
  return found ? { ok: false, issue: found } : { ok: true, text };
}

/** Rust `char::is_control`（Cc）+ U+2028 / U+2029 + 非普通空格的空白。 */
function isControlChar(ch: string): boolean {
  const code = ch.codePointAt(0) ?? 0;
  if (code < 0x20 || (code >= 0x7f && code <= 0x9f)) return true;
  if (code === 0x2028 || code === 0x2029) return true;
  return ch !== ' ' && /\p{White_Space}/u.test(ch);
}

/** 文本里的第一处敏感内容类别（与后端 find_sensitive 的扫描顺序一致）。 */
export function findSensitive(text: string): SensitiveKind | null {
  for (let i = 0; i < text.length; i += 1) {
    const found = text.charCodeAt(i) < 0x80 ? asciiDetectorAt(text, i) : wechatAt(text, i);
    if (found) return found;
  }
  return null;
}

function asciiDetectorAt(text: string, i: number): SensitiveKind | null {
  const ch = text[i];
  switch (true) {
    case ch === '[':
      return markdownLinkAt(text, i);
    case ch === '+' && isDigit(text[i + 1]):
      return phoneAt(text, i);
    case isDigit(ch):
      return phoneAt(text, i) ?? emailAt(text, i) ?? domainAt(text, i);
    case isAlpha(ch) && isWordStart(text, i):
      return schemeAt(text, i) ?? emailAt(text, i) ?? domainAt(text, i) ?? wechatAt(text, i);
    case includes('._%-', ch):
      return emailAt(text, i);
    default:
      return null;
  }
}

/** 词首：前一个字符不是 ASCII 字母数字 / `-` / `.` / `_`。 */
function isWordStart(text: string, i: number): boolean {
  return i === 0 || !/[A-Za-z0-9.\-_]/.test(text[i - 1]);
}

function startsIgnoreCase(text: string, i: number, prefix: string): boolean {
  return text.slice(i, i + prefix.length).toLowerCase() === prefix;
}

/** URL 结束位置：ASCII 字母数字与 URL 字符；去掉结尾标点（含半角右括号）。 */
function urlEnd(text: string, start: number): number {
  let end = start;
  while (end < text.length && (isAlnum(text[end]) || includes(URL_CHARS, text[end]))) end += 1;
  while (end > start && includes('.,);:!?' + "'\"", text[end - 1])) end -= 1;
  return end;
}

/** `http://` / `https://` / `ftp://` / `www.`（后须至少一个字符）。 */
function schemeAt(text: string, i: number): SensitiveKind | null {
  for (const scheme of [...SCHEMES, 'www.']) {
    if (startsIgnoreCase(text, i, scheme) && urlEnd(text, i) > i + scheme.length) return 'url';
  }
  return null;
}

/** `[文字](地址)`。 */
function markdownLinkAt(text: string, i: number): SensitiveKind | null {
  for (let j = i + 1; j + 1 < text.length; j += 1) {
    if (text[j] === ']' && text[j + 1] === '(') {
      return text.indexOf(')', j + 2) === -1 ? null : 'link';
    }
    if (text[j] === '[' || text[j] === ')') return null;
  }
  return null;
}

/** 邮箱：`本地部分@域名.顶级域`。 */
function emailAt(text: string, i: number): SensitiveKind | null {
  if (i > 0 && (isAlnum(text[i - 1]) || includes(LOCAL_CHARS, text[i - 1]))) return null;
  let j = i;
  while (j < text.length && (isAlnum(text[j]) || includes(LOCAL_CHARS, text[j]))) j += 1;
  if (j === i || text[j] !== '@') return null;
  return domainEnd(text, j + 1) === null ? null : 'email';
}

/** 裸域名：`标签(.标签)*.顶级域`，必须从词首开始；后面紧跟端口 / 路径 / 查询时一并当成 URL 跨度。 */
function domainAt(text: string, i: number): SensitiveKind | null {
  if (!isWordStart(text, i)) return null;
  return domainEnd(text, i) === null ? null : 'domain';
}

/** 从 `start` 解析域名，返回结束位置；顶级域须在允许列表里。 */
function domainEnd(text: string, start: number): number | null {
  let lastLabel = '';
  let j = start;
  for (;;) {
    const labelStart = j;
    while (j < text.length && (isAlnum(text[j]) || text[j] === '-')) j += 1;
    if (j === labelStart || text[labelStart] === '-' || text[j - 1] === '-') return null;
    lastLabel = text.slice(labelStart, j);
    if (text[j] === '.') j += 1;
    else break;
  }
  if (!/^[A-Za-z]+$/.test(lastLabel) || !TLDS.has(lastLabel.toLowerCase())) return null;
  return j;
}

/** 手机号样式的数字：≥7 位数字，允许单个空格 / 短横线分隔；可带前导 `+`。 */
function phoneAt(text: string, i: number): SensitiveKind | null {
  let j = text[i] === '+' ? i + 1 : i;
  let digits = 0;
  while (j < text.length) {
    if (isDigit(text[j])) {
      digits += 1;
      j += 1;
    } else if ((text[j] === ' ' || text[j] === '-') && isDigit(text[j + 1]) && digits > 0) {
      j += 1;
    } else {
      break;
    }
  }
  return digits >= 7 ? 'phone' : null;
}

/** 微信号样式：关键字 + ≤6 个间隔 + 字母开头的 6–20 位 ID。 */
function wechatAt(text: string, i: number): SensitiveKind | null {
  for (const keyword of WECHAT_KEYWORDS) {
    const ascii = /^[\x00-\x7f]+$/.test(keyword);
    if (ascii ? !isWordStart(text, i) || !startsIgnoreCase(text, i, keyword) : !text.startsWith(keyword, i)) continue;
    let idStart = -1;
    let gap = 0;
    for (let k = i + keyword.length; k < text.length; ) {
      const ch = String.fromCodePoint(text.codePointAt(k) ?? 0);
      if (isAlnum(ch)) {
        idStart = k;
        break;
      }
      gap += 1;
      if (gap > WECHAT_GAP_CHARS) break;
      k += ch.length;
    }
    if (idStart === -1 || !isAlpha(text[idStart])) continue;
    let end = idStart + 1;
    while (end < text.length && (isAlnum(text[end]) || includes(ID_CHARS, text[end]))) end += 1;
    const len = end - idStart;
    if (len >= WECHAT_ID_MIN && len <= WECHAT_ID_MAX) return 'wechat';
  }
  return null;
}

/** 按码点计数（与后端 `chars().count()` 一致，用于字数提示）。 */
export function charCount(text: string): number {
  return Array.from(text).length;
}
