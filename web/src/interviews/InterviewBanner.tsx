// 对话页面试横幅（M5，PRD §3.8 / F-08）：当前 Agent 会话有进行中的面试时显示岗位 · 模式 · 进度 · 已用时，
// 并给出快捷动作——提示 / 下一题 / 跳过 / 结束面试走 REST `/action`（服务端记行并给 Agent 发一条系统提示），
// 放弃走 REST `/abort`（问答保留、不出报告）。面试完成后变成「报告已生成 → 查看报告」，关闭或换一场后消失。
// 摘要一律以 `interview.update` 事件为准，这里不本地改数；创建与完成只走 MCP 两段确认（下方的确认卡片）。
// 这里只管当前 Pi 会话上的那场（`useInterview` 由对话页调用后传入）；绑定在别的会话上的那场见 ResumeBanner。

import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { CalendarDays, FileText, LoaderCircle, X } from 'lucide-react';
import { api, errorMessage } from '../api';
import { jobLabel } from '../chat/pinned';
import type { useAgentStream } from '../hooks/useAgentStream';
import type { InterviewActionKind, InterviewSummary } from '../types';
import { interviewDifficultyLabel, interviewModeLabel } from './config';
import { actionDisabledReason, ELAPSED_TICK_MS, elapsedSeconds, formatElapsed, pendingFinishTicket, targetText, type ActionDisabledReason } from './progress';

interface InterviewBannerProps {
  stream: ReturnType<typeof useAgentStream>;
  projectId: number | null;
  /** 当前 Pi 会话上的那场（进行中，或等用户关闭的「报告已生成」）；null = 不显示。 */
  interview: InterviewSummary | null;
  onDismiss: () => void;
  /** 「查看报告」：切到面试页并定位这场。 */
  onOpenInterview: (interviewId: number) => void;
}

const BUTTON = 'inline-flex items-center gap-1 rounded-md border border-border bg-panel px-2 py-1 text-xs text-ink-2 hover:bg-hover hover:text-ink disabled:cursor-not-allowed disabled:opacity-50';
const ABORT_BUTTON = 'inline-flex items-center rounded-md border border-bad/40 bg-panel px-2 py-1 text-xs text-bad hover:bg-bad-soft disabled:cursor-not-allowed disabled:opacity-50';

function disabledText(reason: ActionDisabledReason, t: (key: string) => string): string {
  switch (reason) {
    case 'pi_not_ready':
      return t('interviews.banner.disabledPi');
    case 'streaming':
      return t('interviews.banner.disabledStreaming');
    case 'no_question':
      return t('interviews.banner.disabledNoQuestion');
    default:
      return t('interviews.banner.finishPending');
  }
}

export function InterviewBanner({ stream, projectId, interview: current, onDismiss: dismiss, onOpenInterview }: InterviewBannerProps) {
  if (!current) return null;
  if (current.status === 'active') return <ActiveBanner key={current.id} interview={current} stream={stream} projectId={projectId} />;
  if (current.status === 'completed') {
    return <CompletedBanner key={current.id} interview={current} onOpenInterview={onOpenInterview} onDismiss={dismiss} />;
  }
  return null;
}

/** 进行中：岗位 · 模式 · 难度 · 第 n/N 题 · 已答 / 提示 / 跳过 · 已用时 + 快捷动作。 */
function ActiveBanner({ interview, stream, projectId }: { interview: InterviewSummary; stream: ReturnType<typeof useAgentStream>; projectId: number | null }) {
  const { t } = useTranslation();
  const [now, setNow] = useState(() => Date.now());
  const [busy, setBusy] = useState<InterviewActionKind | 'abort' | null>(null);
  const [error, setError] = useState<string | null>(null);
  const piStatus = stream.snapshot?.status ?? null;
  const finishPending = pendingFinishTicket(stream.confirmations, interview.id) !== null;

  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), ELAPSED_TICK_MS);
    return () => window.clearInterval(timer);
  }, []);

  const run = async (kind: InterviewActionKind | 'abort') => {
    if (busy) return;
    if (kind === 'abort' && !window.confirm(t('interviews.banner.abortConfirm'))) return;
    setBusy(kind);
    setError(null);
    try {
      if (kind === 'abort') await api.interviews.abort(interview.id, projectId ?? undefined);
      else await api.interviews.action(interview.id, kind, projectId ?? undefined);
      // 新摘要由 interview.update 事件带回
    } catch (e) {
      setError(t('interviews.banner.actionFailed', { message: errorMessage(e) }));
    } finally {
      setBusy(null);
    }
  };

  const elapsed = formatElapsed(elapsedSeconds(interview.started_at, now));
  const config = `${interviewModeLabel(interview.mode, t)} · ${interviewDifficultyLabel(interview.difficulty ?? 'auto', t)}`;
  const progress =
    interview.asked > 0
      ? t('interviews.banner.progress', { asked: interview.asked, target: targetText(interview), answered: interview.answered, hints: interview.hint_count, skips: interview.skip_count, elapsed })
      : t('interviews.banner.waitingFirst', { elapsed });
  const actions: { kind: InterviewActionKind; label: string }[] = [
    { kind: 'hint', label: t('interviews.banner.hint') },
    { kind: 'next', label: t('interviews.banner.next') },
    { kind: 'skip', label: t('interviews.banner.skip') },
    { kind: 'finish', label: t('interviews.banner.finish') },
  ];

  return (
    <div className="mx-6 mt-3 rounded-lg border border-accent/40 bg-accent-soft/40 px-4 py-2.5 text-sm">
      <div className="flex items-start gap-3">
        <CalendarDays className="mt-0.5 h-4 w-4 shrink-0 text-accent" />
        <div className="min-w-0 flex-1">
          <div className="font-medium text-ink">{t('interviews.banner.activeTitle', { job: jobLabel(interview.job) })}</div>
          <div className="text-xs text-ink-2">
            {config} · {progress}
          </div>
          {finishPending ? <div className="mt-1 text-xs text-ink-2">{t('interviews.banner.finishPending')}</div> : null}
          {error ? <div className="mt-1 text-xs text-bad">{error}</div> : null}
        </div>
        <div className="flex shrink-0 flex-wrap items-center justify-end gap-1.5">
          {actions.map(({ kind, label }) => {
            const reason = actionDisabledReason(kind, interview, piStatus, finishPending);
            return (
              <button key={kind} type="button" disabled={busy !== null || reason !== null} title={reason ? disabledText(reason, t) : undefined} onClick={() => void run(kind)} className={kind === 'finish' ? `${BUTTON} border-accent/60 text-accent` : BUTTON}>
                {busy === kind ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : null}
                {label}
              </button>
            );
          })}
          <button type="button" disabled={busy !== null} onClick={() => void run('abort')} className={ABORT_BUTTON}>
            {busy === 'abort' ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : null}
            {t('interviews.banner.abort')}
          </button>
        </div>
      </div>
    </div>
  );
}

/** 已完成：总分 + 「查看报告」；关闭后不再显示（同会话再面一场会重新出现）。 */
function CompletedBanner({ interview, onOpenInterview, onDismiss }: { interview: InterviewSummary; onOpenInterview: (interviewId: number) => void; onDismiss: () => void }) {
  const { t } = useTranslation();
  const score = interview.total_score === null ? '—' : String(interview.total_score);
  return (
    <div className="mx-6 mt-3 flex items-start gap-3 rounded-lg border border-ok/40 bg-ok-soft px-4 py-2.5 text-sm">
      <FileText className="mt-0.5 h-4 w-4 shrink-0 text-ok" />
      <div className="min-w-0 flex-1">
        <div className="font-medium text-ink">{t('interviews.banner.completedTitle', { score })}</div>
        <div className="truncate text-xs text-ink-2">
          {jobLabel(interview.job)} · {interviewModeLabel(interview.mode, t)} · {t('interviews.banner.completedMeta', { asked: interview.asked, target: targetText(interview) })}
        </div>
      </div>
      <button type="button" onClick={() => onOpenInterview(interview.id)} className={BUTTON}>
        {t('interviews.banner.viewReport')}
      </button>
      <button type="button" onClick={onDismiss} className="shrink-0 rounded p-0.5 text-ink-3 hover:bg-hover hover:text-ink" title={t('common.close')}>
        <X className="h-4 w-4" />
      </button>
    </div>
  );
}
