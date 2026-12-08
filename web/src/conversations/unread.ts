// 会话未读数的纯逻辑（M6，PRD F-06；ARCH §10.2）。服务端 `GET /api/conversations/unread` 给出方向内未读 > 0 的岗位：
// 未读 = 对方消息里晚于该会话已读水位的条数；只有界面经 REST 读取会话详情与本人发送成功会推进水位，Agent 经 MCP 读取不推进。
// 所以界面只做三件事：整体应用快照、抽屉读到详情后乐观清掉该岗位、在会话相关的工具调用结束后重取
// （Agent 带 refresh 的读取与平台写都会让服务端的未读变化，而这些变化不一定带 `conversation.update`）。Vitest 在 node 环境直接测试。

import { toolBaseName } from '../agent/toolSummary';
import type { ToolRun } from '../hooks/useAgentStream';
import type { ConversationUnread } from '../types';

/** 岗位 id → 未读条数（只含 > 0 的）。 */
export type UnreadMap = Record<number, number>;

/** 会话内容可能在服务端变化的工具：读取（`refresh` 会同步落库）与三种平台写（发送成功即已读）。 */
export const CONVERSATION_TOOLS: ReadonlySet<string> = new Set(['get_conversation', 'list_conversations', 'send_greeting', 'send_message', 'exchange_wechat']);

/** 应用服务端快照：整体替换——服务端只返回未读 > 0 的岗位，不在列表里的就是 0。 */
export function applyUnreadSnapshot(items: ConversationUnread[]): UnreadMap {
  const next: UnreadMap = {};
  for (const item of items) {
    if (item.unread_count > 0) next[item.job_id] = item.unread_count;
  }
  return next;
}

/** 抽屉读到会话详情（服务端已标记已读）后清掉该岗位；本来就没有未读时原样返回。 */
export function clearUnread(map: UnreadMap, jobId: number): UnreadMap {
  if (!(jobId in map)) return map;
  const next = { ...map };
  delete next[jobId];
  return next;
}

/** 某个岗位的未读数；没有选中岗位时为 0。 */
export function unreadCount(map: UnreadMap, jobId: number | null): number {
  return jobId === null ? 0 : (map[jobId] ?? 0);
}

/**
 * 已结束（成功或出错）的会话相关工具调用标识，按 id 排序：它变了说明服务端的会话内容可能变了，要重取快照。
 * 两段确认的平台写预览与执行各算一次——预览不改会话，多取一次无害；执行中的调用不算（还没落库）。
 */
export function conversationRunsKey(toolRuns: Record<string, ToolRun>): string {
  return Object.entries(toolRuns)
    .filter(([, run]) => run.status !== 'running' && CONVERSATION_TOOLS.has(toolBaseName(run.toolName)))
    .map(([toolCallId]) => toolCallId)
    .sort()
    .join(',');
}
