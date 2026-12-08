// 当前 Agent 会话的模拟面试（M5，PRD §3.8；ARCH §9.3 `interview.update`）：挂载 / 切方向 / 切会话 / 补偿重载后用
// `GET /api/interviews?status=active` 水合，之后吃 `/ws/agent` 的 `interview.update`（载荷是整份面试摘要）。
// 只暴露绑定到当前 Pi 会话的那场：active → 对话页横幅跟进并给出快捷动作；completed → 「报告已生成」直到用户关闭；
// aborted → 不显示。创建与完成只走 MCP 两段确认，这里没有任何写入。
// 恢复（M6，F-08-07）：同一份水合里绑定在**别的** Pi 会话上的 active 面试作为 `stale` 交出去（interviews/resume.ts），
// 对话页据此提示「回到面试」——切回那个会话后会话 id 变化，这里重新水合，它就成了 `current`。

import { useCallback, useEffect, useRef, useState } from 'react';
import { api } from '../api';
import type { InterviewSummary } from '../types';
import { applyInterviewEvents, staleInterview } from '../interviews/resume';
import type { InterviewUpdated, useAgentStream } from './useAgentStream';

type Stream = ReturnType<typeof useAgentStream>;

/** 水合结果：请求发出时的 seq + 当时方向内全部进行中的面试。 */
interface Hydrated {
  projectId: number;
  seq: number;
  items: InterviewSummary[];
}

/**
 * 事件表里属于该 Pi 会话、应当显示的那一条：晚于水合的事件以事件为准（水合之后的变化只有事件知道）；
 * 不晚于水合的只剩「报告已生成」仍有效（要留到用户关闭），active 以水合为准（事件可能已被后续变化覆盖），aborted 不显示。
 */
export function pickCurrentInterview(events: Record<number, InterviewUpdated>, sessionId: string, hydratedSeq: number): InterviewUpdated | null {
  let newer: InterviewUpdated | null = null;
  let completed: InterviewUpdated | null = null;
  for (const event of Object.values(events)) {
    if (event.summary.pi_session_id !== sessionId) continue;
    if (event.seq > hydratedSeq) {
      if (newer === null || event.seq > newer.seq) newer = event;
    } else if (event.summary.status === 'completed' && (completed === null || event.seq > completed.seq)) {
      completed = event;
    }
  }
  return newer ?? completed;
}

export interface InterviewView {
  /** 当前 Pi 会话上的那场（进行中，或等用户关闭的「报告已生成」）；null = 不显示横幅。 */
  current: InterviewSummary | null;
  dismiss: () => void;
  /** 绑定在别的 Pi 会话上的进行中面试（最近开始的一场）；null = 没有。 */
  stale: InterviewSummary | null;
}

export function useInterview(stream: Stream, projectId: number | null): InterviewView {
  const sessionId = stream.snapshot?.session?.id ?? null;
  const events = stream.interview;
  const dataRevision = stream.dataRevision;
  const lastSeqRef = useRef(stream.lastSeq);
  lastSeqRef.current = stream.lastSeq;
  const requestRef = useRef(0);
  // 挂载即以当前 seq 为水合基线：之前的事件里只有终态摘要值得显示，进行中的面试等水合结果
  const [hydrated, setHydrated] = useState<Hydrated>(() => ({ projectId: projectId ?? 0, seq: stream.lastSeq, items: [] }));

  useEffect(() => {
    const generation = ++requestRef.current;
    if (projectId === null || sessionId === null) return undefined;
    const seq = lastSeqRef.current;
    void api.interviews
      .list({ status: 'active' }, projectId)
      .then((items) => {
        if (generation !== requestRef.current) return;
        setHydrated({ projectId, seq, items });
      })
      .catch(() => {
        // 水合失败：沿用现有结果，下一条事件 / 下次重载再试
      });
  }, [projectId, sessionId, dataRevision]);

  const sameProject = hydrated.projectId === projectId;
  // 水合结果叠加其后的事件 = 方向上此刻全部进行中的面试；切方向后旧方向的水合作废，等新的水合
  const active = sameProject ? applyInterviewEvents(hydrated.items, events, hydrated.seq, projectId) : [];
  const live = sessionId === null ? null : pickCurrentInterview(events, sessionId, sameProject ? hydrated.seq : 0);
  const summary = live ? live.summary : (active.find((item) => item.pi_session_id === sessionId) ?? null);
  const current = summary !== null && summary.id !== stream.dismissedInterviewId && summary.status !== 'aborted' ? summary : null;
  const stale = staleInterview(active, sessionId);
  // 关闭只作用于当前这场：之后同会话的新面试照常显示
  const currentIdRef = useRef<number | null>(null);
  currentIdRef.current = current?.id ?? null;
  const dismissInterview = stream.dismissInterview;
  const dismiss = useCallback(() => {
    if (currentIdRef.current !== null) dismissInterview(currentIdRef.current);
  }, [dismissInterview]);
  return { current, dismiss, stale };
}
