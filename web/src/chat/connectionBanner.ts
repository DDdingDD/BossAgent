// 连接 / 模型失败横幅（M6 阶段 B，ARCH §16 风险表）：Pi 自动重试结束后末尾仍是错误时，把错误原文归类成一句话说明，
// 并给出「重新发送上一条」与「检查模型配置」。失败只在错误已定型（不在自动重试中、Agent 已回到 Ready）时成立；
// 归类只看错误文本，不发任何请求（词汇参考已安装 Pi `pi-ai` 的 `utils/retry.js` 与各提供商的常见报错）。
// Vitest 在 node 环境直接测试。

import type { AutoRetry } from '../hooks/useAgentStream';
import type { PiStatus } from '../types';
import { messageText } from '../util';
import { splitTrailingPinned } from './pinned';
import type { FoldedMessage } from './retryFolding';

export type ErrorClass = 'auth' | 'quota' | 'rate_limit' | 'model' | 'timeout' | 'network' | 'other';

/** 从上到下首个命中生效；状态码要求前后不是字母数字（避免命中请求 id、字节数一类的数字）。 */
const RULES: readonly [ErrorClass, RegExp][] = [
  ['auth', /\b(?:401|403)\b|api[ _-]?key|\bauth\b|authori[sz]|unauthori[sz]ed|authenticat|forbidden|permission|access denied|令牌|鉴权|认证|密钥|无权|权限/i],
  ['quota', /\b(?:402|1113|1308)\b|quota|out of budget|billing|\bbalance\b|\bcredits?\b|usage.?limit|套餐|余额|额度|欠费|资源包/i],
  ['rate_limit', /\b(?:429|1302|1305)\b|rate.?limit|too many requests|throttl|overload|at capacity|high demand|server.?busy|ResourceExhausted|频率|限流|并发|过于频繁|繁忙/i],
  ['model', /\b404\b|valid model|no such model|not a chat model|model.{0,80}(?:not exist|not found|does not exist|unknown|invalid|not supported|decommissioned)|模型(?:不存在|不支持|无效|下线|未找到)/i],
  ['timeout', /\b(?:504|524)\b|time.?d? ?out|deadline|超时/i],
  [
    'network',
    /fetch failed|ECONN|EPIPE|ENOTFOUND|EAI_AGAIN|EHOSTUNREACH|ENETUNREACH|getaddrinfo|socket|connection|network|upstream|terminated|disconnected|stream (?:ended|closed|was interrupted)|http\/?2|websocket|\breset\b|provider returned|api_error|server.?error|server had an error|internal.?error|unavailable|\b(?:500|502|503|520|521|522|523|525)\b|无法连接|连接失败|网络|服务不可用|服务端/i,
  ],
];

/** 文档链接里的字样（如 OpenAI 额度报错里的 `…/error-codes/api-keys`）不参与归类。 */
export function classifyModelError(text: string): ErrorClass {
  const body = String(text ?? '').replace(/https?:\/\/\S+/g, ' ');
  for (const [cls, pattern] of RULES) if (pattern.test(body)) return cls;
  return 'other';
}

export interface FailureInfo {
  class: ErrorClass;
  /** 末尾那条错误的原文（可能为空串）。 */
  message: string;
  /** 这一串里被折叠掉的自动重试次数。 */
  retries: number;
}

/** 末尾的失败已定型（不在自动重试中、Agent 不在生成、最后一条是出错的助手消息）时返回失败信息，否则 null。 */
export function deriveFailure(items: FoldedMessage[], retry: AutoRetry | null, status: PiStatus): FailureInfo | null {
  if (retry || status !== 'ready' || items.length === 0) return null;
  const last = items[items.length - 1];
  if (last.message.role !== 'assistant' || last.message.stopReason !== 'error') return null;
  const message = last.message.errorMessage ?? '';
  return { class: classifyModelError(message), message, retries: last.foldedErrors };
}

export interface ResendablePrompt {
  /** 原请求的完整消息，包括末尾的岗位引用行。 */
  text: string;
  /** 原请求的结构化岗位绑定；没有则为 null。 */
  pinnedJobId: number | null;
}

/** 失败之前最后一条普通用户消息；重发必须重放原文和原岗位绑定，不能使用点击重发时的当前固定岗位。 */
export function resendablePrompt(items: FoldedMessage[]): ResendablePrompt | null {
  for (let i = items.length - 1; i >= 0; i -= 1) {
    const message = items[i].message;
    if (message.role !== 'user') continue;
    const text = messageText(message.content);
    const trimmed = text.trim();
    if (!trimmed || trimmed.startsWith('[BossAgent')) return null;
    return { text, pinnedJobId: splitTrailingPinned(text)?.id ?? null };
  }
  return null;
}

/** 横幅标题 / 说明的 i18n 键。 */
export const FAILURE_TITLE: Record<ErrorClass, string> = {
  auth: 'chat.failureAuthTitle',
  quota: 'chat.failureQuotaTitle',
  rate_limit: 'chat.failureRateLimitTitle',
  model: 'chat.failureModelTitle',
  timeout: 'chat.failureTimeoutTitle',
  network: 'chat.failureNetworkTitle',
  other: 'chat.failureOtherTitle',
};

export const FAILURE_HINT: Record<ErrorClass, string> = {
  auth: 'chat.failureAuthHint',
  quota: 'chat.failureQuotaHint',
  rate_limit: 'chat.failureRateLimitHint',
  model: 'chat.failureModelHint',
  timeout: 'chat.failureTimeoutHint',
  network: 'chat.failureNetworkHint',
  other: 'chat.failureOtherHint',
};
