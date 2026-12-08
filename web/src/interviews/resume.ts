// 面试中断恢复的纯函数（M6，PRD F-08-07 / AC-08-6）：重启应用、Pi 未能续上会话、或用户自己切走之后，active 面试仍绑定在
// 原来的 Pi 会话上（重启 / 崩溃不中止，ADR-030）。对话页据此找出「绑定在别的会话上的那场」，提示回到面试或放弃。
// 恢复只做两件事：切回它绑定的会话（`POST /api/sessions/:id/switch` 对面试自己的会话不中止）或调用现有的 abort——没有重新绑定。

import type { InterviewUpdated } from '../hooks/useAgentStream';
import type { AgentSessionItem, InterviewSummary, PiStatus } from '../types';

/**
 * 水合时方向内全部进行中的面试，叠加水合之后到达的 `interview.update`：晚于水合（`seq > sinceSeq`）的事件按面试 id 覆盖，
 * 事件说已结束（completed / aborted）的移出，水合之后才创建的（别的会话里开的）加入。更早的事件已反映在水合结果里，不再叠加。
 */
export function applyInterviewEvents(hydrated: InterviewSummary[], events: Record<number, InterviewUpdated>, sinceSeq: number, projectId: number | null): InterviewSummary[] {
  const active = new Map<number, InterviewSummary>();
  for (const item of hydrated) {
    if (item.status === 'active') active.set(item.id, item);
  }
  for (const event of Object.values(events)) {
    if (event.seq <= sinceSeq) continue;
    if (projectId !== null && event.summary.project_id !== projectId) continue;
    if (event.summary.status === 'active') active.set(event.summary.id, event.summary);
    else active.delete(event.summary.id);
  }
  return [...active.values()];
}

function timeOf(text: string): number {
  const value = Date.parse(text);
  return Number.isFinite(value) ? value : 0;
}

/**
 * 绑定在别的 Pi 会话上的进行中面试（要恢复的那场）：多场时取最近开始的一场（处理完一场再看下一场）。
 * 没有当前 Pi 会话（Pi 未启动 / 快照还没有会话）时无从比较，不提示。
 */
export function staleInterview(active: InterviewSummary[], currentSessionId: string | null): InterviewSummary | null {
  if (currentSessionId === null) return null;
  let newest: InterviewSummary | null = null;
  for (const item of active) {
    if (item.status !== 'active' || item.pi_session_id === currentSessionId) continue;
    if (newest === null) {
      newest = item;
      continue;
    }
    const started = timeOf(item.started_at);
    const newestStarted = timeOf(newest.started_at);
    if (started > newestStarted || (started === newestStarted && item.id > newest.id)) newest = item;
  }
  return newest;
}

/** 面试绑定的 Pi 会话在当前方向会话索引里的那一行；索引里没有（会话文件已删、Pi 未能续上）→ null，这时只能放弃。 */
export function sessionForInterview(sessions: AgentSessionItem[], interview: InterviewSummary): AgentSessionItem | null {
  return sessions.find((item) => item.pi_session_id === interview.pi_session_id) ?? null;
}

export type ResumeDisabledReason = 'busy' | 'offline';

/** 「回到面试」要切会话，而切会话会先打断 Agent 正在生成的回复：Agent 正在回复 / 正在切换时不可点（与侧栏切会话一致）；
 *  Pi 没在运行（未启动、崩溃、正在停止）时切不了，同样不可点。已选好模型与否不影响（回到会话本身不需要模型）。 */
export function resumeDisabledReason(status: PiStatus | null): ResumeDisabledReason | null {
  if (status === 'streaming' || status === 'switching') return 'busy';
  if (status !== 'ready' && status !== 'no_model') return 'offline';
  return null;
}
