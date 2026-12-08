// 对话页「回到面试」横幅（M6，PRD F-08-07 / AC-08-6）：方向里有进行中的面试绑定在别的 Pi 会话上（重启后 Pi 没回到原会话、
// 或用户自己切走了）时显示在面试横幅之上。它所在的会话还在会话索引里 → 「回到面试」切回那个会话（面试横幅随后在这页出现）；
// 会话已不存在 → 只能「放弃这场面试」（REST `/abort`：问答保留、不出报告）。这里不重新绑定面试，也不发任何面试指令。

import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { CalendarDays, LoaderCircle, RefreshCw } from 'lucide-react';
import { api, errorMessage } from '../api';
import { jobLabel } from '../chat/pinned';
import type { useAgentStream } from '../hooks/useAgentStream';
import type { AgentSessionItem, InterviewSummary } from '../types';
import { formatTime } from '../util';
import { targetText } from './progress';
import { resumeDisabledReason, sessionForInterview } from './resume';

interface ResumeBannerProps {
  interview: InterviewSummary;
  projectId: number | null;
  /** 只看 Agent 状态：正在回复 / Pi 未运行时不能切会话。 */
  stream: ReturnType<typeof useAgentStream>;
  /** 切回这场面试绑定的会话并留在对话页（App 提供：会话不存在 / 切换失败时由它提示，返回 false）。 */
  onResume: (interview: InterviewSummary) => Promise<boolean>;
}

const BUTTON = 'inline-flex items-center gap-1 rounded-md border border-border bg-panel px-2 py-1 text-xs text-ink-2 hover:bg-hover hover:text-ink disabled:cursor-not-allowed disabled:opacity-50';
const PRIMARY = 'inline-flex items-center gap-1 rounded-md bg-accent px-2.5 py-1 text-xs font-medium text-white hover:bg-accent-hover disabled:cursor-not-allowed disabled:opacity-50';
const ABORT_BUTTON = 'inline-flex items-center rounded-md border border-bad/40 bg-panel px-2 py-1 text-xs text-bad hover:bg-bad-soft disabled:cursor-not-allowed disabled:opacity-50';

export function ResumeBanner({ interview, projectId, stream, onResume }: ResumeBannerProps) {
  const { t } = useTranslation();
  // undefined = 会话索引读取中；null = 这场面试绑定的会话已不在索引里
  const [session, setSession] = useState<AgentSessionItem | null | undefined>(undefined);
  const [listError, setListError] = useState<string | null>(null);
  const [listNonce, setListNonce] = useState(0);
  const [busy, setBusy] = useState<'resume' | 'abort' | null>(null);
  const [error, setError] = useState<string | null>(null);

  // 换了一场要恢复的面试就重读会话索引；这场被放弃 / 结束后横幅随之卸载
  useEffect(() => {
    let cancelled = false;
    setSession(undefined);
    setListError(null);
    api.sessions
      .list()
      .then((items) => {
        if (!cancelled) setSession(sessionForInterview(items, interview));
      })
      .catch((e: unknown) => {
        if (cancelled) return;
        setListError(errorMessage(e));
      });
    return () => {
      cancelled = true;
    };
  }, [interview.id, interview.pi_session_id, listNonce]);

  // 切会话会先打断 Agent 正在生成的回复：Agent 正忙 / Pi 未运行时「回到面试」不可点（放弃不受影响）
  const blocked = resumeDisabledReason(stream.snapshot?.status ?? null);
  const resumeHint = blocked === 'busy' ? t('interviews.resume.disabledBusy') : blocked === 'offline' ? t('interviews.resume.disabledOffline') : (session?.title ?? undefined);

  const resume = async () => {
    if (busy || blocked) return;
    setBusy('resume');
    setError(null);
    try {
      await onResume(interview);
    } catch (e) {
      setError(t('interviews.resume.failed', { message: errorMessage(e) }));
    } finally {
      setBusy(null);
    }
  };

  const abort = async () => {
    if (busy) return;
    if (!window.confirm(t('interviews.banner.abortConfirm'))) return;
    setBusy('abort');
    setError(null);
    try {
      await api.interviews.abort(interview.id, projectId ?? undefined);
      // 新摘要（aborted）由 interview.update 事件带回，横幅随之消失
    } catch (e) {
      setError(t('interviews.banner.actionFailed', { message: errorMessage(e) }));
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="mx-6 mt-3 rounded-lg border border-warn/40 bg-warn-soft px-4 py-2.5 text-sm">
      <div className="flex items-start gap-3">
        <CalendarDays className="mt-0.5 h-4 w-4 shrink-0 text-warn" />
        <div className="min-w-0 flex-1">
          <div className="font-medium text-ink">{t('interviews.resume.title', { job: jobLabel(interview.job) })}</div>
          <div className="text-xs text-ink-2">
            {interview.asked > 0
              ? t('interviews.resume.meta', { asked: interview.asked, target: targetText(interview), answered: interview.answered, time: formatTime(interview.started_at) })
              : t('interviews.resume.metaWaiting', { time: formatTime(interview.started_at) })}
          </div>
          {session === null ? <div className="mt-1 text-xs text-warn">{t('interviews.resume.orphan')}</div> : <div className="mt-1 text-xs text-ink-3">{t('interviews.resume.body')}</div>}
          {listError ? (
            <div className="mt-1 flex items-center gap-2 text-xs text-bad">
              <span>{t('interviews.resume.sessionsFailed', { message: listError })}</span>
              <button type="button" disabled={busy !== null} onClick={() => setListNonce((n) => n + 1)} className={BUTTON} title={t('interviews.resume.retryHint')}>
                <RefreshCw className="h-3.5 w-3.5" />
                {t('common.retry')}
              </button>
            </div>
          ) : null}
          {error ? <div className="mt-1 text-xs text-bad">{error}</div> : null}
        </div>
        <div className="flex shrink-0 flex-wrap items-center justify-end gap-1.5">
          {session ? (
            <button type="button" disabled={busy !== null || blocked !== null} onClick={() => void resume()} className={PRIMARY} title={resumeHint}>
              {busy === 'resume' ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : null}
              {t('interviews.resume.resume')}
            </button>
          ) : null}
          <button type="button" disabled={busy !== null} onClick={() => void abort()} className={ABORT_BUTTON}>
            {busy === 'abort' ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : null}
            {t('interviews.resume.abort')}
          </button>
        </div>
      </div>
    </div>
  );
}
