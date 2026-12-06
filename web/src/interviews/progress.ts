// 面试进度与快捷动作的纯函数（M5，PRD §3.8；ARCH §9.2）：横幅的第 n/N 题、已用时、按钮可用性、
// 待批准的「提交面试报告」票据、按岗位 / 方向取 `interview.update` 的 seq。Vitest 在 node 环境直接测试。

import type { InterviewUpdated } from '../hooks/useAgentStream';
import type { InterviewActionKind, InterviewSummary, PiStatus, Ticket } from '../types';
import { isRecord } from '../util';

export type ActionDisabledReason = 'pi_not_ready' | 'streaming' | 'no_question' | 'finish_pending';

/** 快捷动作都要 Agent 回一条消息：Pi 未就绪 / 正在回复时不可用（服务端对流式中的 Pi 回 409 `WRITE_IN_PROGRESS`）；
 *  提示 / 下一题 / 跳过还要已经问过题；「提交报告」票据待批准时不再发指令（面试即将结束）。 */
export function actionDisabledReason(
  kind: InterviewActionKind,
  interview: InterviewSummary,
  piStatus: PiStatus | null,
  finishPending = false,
): ActionDisabledReason | null {
  if (piStatus !== 'ready') return piStatus === 'streaming' ? 'streaming' : 'pi_not_ready';
  if (finishPending) return 'finish_pending';
  if (kind !== 'finish' && interview.asked < 1) return 'no_question';
  return null;
}

export const ELAPSED_TICK_MS = 1000;

/** 开始时间到 `now`（毫秒）的整秒数；解析失败或时间异常 → 0。 */
export function elapsedSeconds(startedAt: string, now: number): number {
  const start = new Date(startedAt).getTime();
  if (!Number.isFinite(start)) return 0;
  return Math.max(0, Math.floor((now - start) / 1000));
}

/** `m:ss`；满一小时 `h:mm:ss`。 */
export function formatElapsed(seconds: number): string {
  const total = Math.max(0, Math.floor(Number.isFinite(seconds) ? seconds : 0));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const secs = String(total % 60).padStart(2, '0');
  return hours > 0 ? `${hours}:${String(minutes).padStart(2, '0')}:${secs}` : `${minutes}:${secs}`;
}

/** 这场面试上尚未终结的「提交面试报告」票据（Agent 已生成报告，等用户在确认卡片上批准）；没有 → null。 */
export function pendingFinishTicket(confirmations: Record<string, Ticket>, interviewId: number): Ticket | null {
  return (
    Object.values(confirmations).find((ticket) => {
      if ((ticket.status !== 'pending' && ticket.status !== 'approved') || ticket.action !== 'finish_interview') return false;
      const target = ticket.preview.target;
      return isRecord(target) && target.interview_id === interviewId;
    }) ?? null
  );
}

/** 某个岗位最近一次 `interview.update` 的 seq（0 = 没见过）：抽屉据此重拉「模拟面试记录」。 */
export function interviewSeqForJob(events: Record<number, InterviewUpdated>, jobId: number): number {
  let seq = 0;
  for (const event of Object.values(events)) {
    if (event.summary.job_id === jobId && event.seq > seq) seq = event.seq;
  }
  return seq;
}

/** 方向内任何一场面试最近一次变更的 seq（0 = 没见过）：面试页的列表与详情据此重读。 */
export function interviewSeq(events: Record<number, InterviewUpdated>): number {
  let seq = 0;
  for (const event of Object.values(events)) {
    if (event.seq > seq) seq = event.seq;
  }
  return seq;
}

/** 题量显示：方案没有目标题量时用「—」。 */
export function targetText(interview: InterviewSummary): string {
  return interview.question_target === null ? '—' : String(interview.question_target);
}
