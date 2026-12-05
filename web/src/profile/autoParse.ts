// 上传后自动触发 resume-match（PRD F-03-02）：Pi 就绪时由界面自动发送技能命令；
// 任何一步不满足（未就绪 / 连接断开 / 已切到别的方向 / 服务端未受理）都保留待解析状态，由「开始解析」按钮兜底。
// 纯函数，App 负责保存状态与发请求。

import type { ConnectionState } from '../hooks/useAgentStream';
import type { PiStatus } from '../types';

/** 技能命令（Pi 1.6 的 `/skill:` 展开等价于发送 SKILL.md 正文；技能正文也已由扩展内联进系统提示）。 */
export const RESUME_MATCH_PROMPT = '/skill:resume-match';
/** 生成求职画像 = 同一技能的流程 B。 */
export const PROFILE_PROMPT = `${RESUME_MATCH_PROMPT} 生成求职画像`;

export interface PendingParse {
  projectId: number;
  resumeId: number;
  version: number;
}

export interface AgentAvailability {
  projectId: number | null;
  status: PiStatus | null;
  connection: ConnectionState;
}

export type AutoSendBlocker = 'none' | 'no_pending' | 'other_project' | 'not_ready' | 'offline';

/** 只在上传所属方向展示待解析按钮 / 横幅；App 保留原始状态，切回后仍可继续。 */
export function pendingParseForProject(pending: PendingParse | null, projectId: number | null): PendingParse | null {
  return pending !== null && pending.projectId === projectId ? pending : null;
}

/** 自动发送的前提：有待解析的上传、仍是上传时的方向、Pi 就绪、WS 连着。 */
export function autoSendBlocker(pending: PendingParse | null, current: AgentAvailability): AutoSendBlocker {
  if (!pending) return 'no_pending';
  if (pending.projectId !== current.projectId) return 'other_project';
  if (current.status !== 'ready') return 'not_ready';
  if (current.connection !== 'open') return 'offline';
  return 'none';
}

/** 服务端对 prompt 的处置：`started` / `queued` 才算交给了模型；`handled`（本地命令，不产生 run）或其他值按未受理处理。 */
export function dispositionAccepted(disposition: string): boolean {
  return disposition === 'started' || disposition === 'queued';
}
