// 待核对列表（M4，PRD F-09-09 / AC-10-21；ARCH §10.7）：尝试点之后未能独立核验送达的尝试（needs_manual_review）由用户在
// BOSS App 里核对后补录——「已发送」/「未发送」只接受用户判断，服务端据此回填消息送达状态与预占；系统不会自动重发。
// 列表在挂载 / 换方向时拉取，在途尝试状态变化（attempt.update → activeAttempt）时再拉一次。

import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Check, LoaderCircle, X } from 'lucide-react';
import { api, errorMessage } from '../../api';
import type { TaskStream } from '../../hooks/useTaskStream';
import { TONE_BADGE, actionLabelKey, attemptStatusLabelKey, attemptTarget, channelLabelKey } from '../../messaging/write';
import type { WriteAttemptView } from '../../types';
import { formatTime } from '../../util';

const BUTTON = 'inline-flex items-center gap-1 rounded-md border border-border bg-panel px-2.5 py-1 text-xs font-medium text-ink-2 hover:bg-hover disabled:cursor-not-allowed disabled:opacity-50';

export function AttemptReviewList({ projectId, tasks, onNotice }: { projectId: number | null; tasks: TaskStream; onNotice: (message: string) => void }) {
  const { t } = useTranslation();
  const [items, setItems] = useState<WriteAttemptView[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<number | null>(null);
  const requestGenerationRef = useRef(0);

  const load = useCallback(
    async (initial: boolean) => {
      const generation = ++requestGenerationRef.current;
      if (initial) {
        setItems([]);
        setLoaded(false);
      }
      try {
        const list = projectId === null ? [] : await api.attempts.list(projectId, 'needs_manual_review');
        if (generation !== requestGenerationRef.current) return;
        setItems(list);
        setError(null);
        setLoaded(true);
      } catch (e) {
        if (generation !== requestGenerationRef.current) return;
        setError(t('attempts.loadFailed', { message: errorMessage(e) }));
        setLoaded(true);
      }
    },
    [projectId, t],
  );

  useEffect(() => {
    void load(true);
    return () => {
      requestGenerationRef.current += 1;
    };
  }, [load]);

  // 在途尝试进入待核对 / 被补录（attempt.update → activeAttempt 变化）时刷新；首次挂载的初始请求已覆盖当前状态
  const attemptSignature = tasks.activeAttempt ? `${tasks.activeAttempt.id}:${tasks.activeAttempt.status}` : '';
  const seenSignatureRef = useRef(attemptSignature);
  useEffect(() => {
    if (attemptSignature === seenSignatureRef.current) return;
    seenSignatureRef.current = attemptSignature;
    void load(false);
  }, [attemptSignature, load]);

  const resolve = async (attempt: WriteAttemptView, result: 'verified' | 'not_sent') => {
    if (attempt.id === null || busyId !== null) return;
    const id = attempt.id;
    setBusyId(id);
    setError(null);
    try {
      await api.attempts.resolve(id, result, projectId ?? undefined);
      onNotice(t(`attempts.resolved.${result}`, { target: attemptTarget(attempt) }));
      await load(false);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusyId(null);
    }
  };

  return (
    <>
      <p className="text-xs text-ink-3">{t('attempts.hint')}</p>
      {error ? <div className="mt-2 text-sm text-bad">{error}</div> : null}
      {!loaded ? (
        <p className="mt-2 text-sm text-ink-3">{t('common.loading')}</p>
      ) : items.length === 0 ? (
        <p className="mt-2 text-sm text-ink-3">{t('attempts.empty')}</p>
      ) : (
        <ul className="mt-2 divide-y divide-border rounded-md border border-border text-sm">
          {items.map((attempt) => (
            <li key={attempt.id ?? attempt.reserved_at} className="flex flex-wrap items-center gap-2 px-3 py-2">
              <span className={`shrink-0 rounded-full px-2 py-0.5 text-xs font-medium ${TONE_BADGE.warn}`}>{t(attemptStatusLabelKey(attempt.status))}</span>
              <span className="min-w-0 truncate text-ink">{attemptTarget(attempt)}</span>
              <span className="text-xs text-ink-3">
                {t(actionLabelKey(attempt.action), { defaultValue: attempt.action })} · {t(channelLabelKey(attempt.channel), { defaultValue: attempt.channel })} · {formatTime(attempt.attempted_at)}
              </span>
              {attempt.error_code ? <span className="font-mono text-xs text-warn">{attempt.error_code}</span> : null}
              <span className="ml-auto flex shrink-0 gap-1.5">
                <button type="button" disabled={busyId !== null} onClick={() => void resolve(attempt, 'verified')} className={`${BUTTON} border-ok/40 text-ok hover:bg-ok-soft`}>
                  {busyId === attempt.id ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <Check className="h-3.5 w-3.5" />}
                  {t('attempts.verified')}
                </button>
                <button type="button" disabled={busyId !== null} onClick={() => void resolve(attempt, 'not_sent')} className={BUTTON}>
                  {busyId === attempt.id ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <X className="h-3.5 w-3.5" />}
                  {t('attempts.notSent')}
                </button>
              </span>
            </li>
          ))}
        </ul>
      )}
    </>
  );
}
