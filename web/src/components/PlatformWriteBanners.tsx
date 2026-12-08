// 平台写横幅（M4，PRD F-10-08 / F-09-08 / F-09-09；ARCH §11.6）：独立于 TaskPanel，没有任务时也可见。
// ① 熔断：任一 scope 打开 → 红色横幅 +「去设置」（解除前不恢复，重启也不自动解除）；
// ② 在途尝试：T1 预占到终态之间显示「正在执行：公司 · 职位」，提醒用户在浏览器窗口里监督——
//    页面通道的尝试另附「在浏览器中查看」（M4b；服务端对同一方向的页面写不互斥，切换不新开标签）；
// ③ 最近一次界面执行的结论（含 unverified 黄色提示与 warnings），用户关闭或换方向后消失。

import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { AlertTriangle, ExternalLink, LoaderCircle, ShieldOff, X } from 'lucide-react';
import type { TaskStream } from '../hooks/useTaskStream';
import { TONE_BADGE, TONE_BANNER, actionLabelKey, attemptTarget, breakerLabelKey, breakerReasonText, channelLabelKey, isAttemptInFlight, openBreakerScopes, outcomeLabelKey, outcomeTone, runsInBrowser, writeErrorText } from '../messaging/write';
import type { WriteOutcome } from '../types';
import { formatTime } from '../util';

export interface PlatformWriteBannersProps {
  tasks: TaskStream;
  outcome: WriteOutcome | null;
  onDismissOutcome: () => void;
  onOpenSettings: () => void;
  /** 「在浏览器中查看」（仅页面通道的在途尝试）：把方向专属 Chrome 的聊天页切到前台；失败在横幅上提示。 */
  onFocusBrowser?: () => Promise<void>;
}

/** 结论横幅的目标：优先尝试行；点前判定（无尝试行）时用会话里的岗位。 */
function outcomeTarget(outcome: WriteOutcome): string {
  if (outcome.attempt) return attemptTarget(outcome.attempt);
  return outcome.conversation ? attemptTarget({ company: outcome.conversation.job.company, job_title: outcome.conversation.job.title }) : '';
}

export function PlatformWriteBanners({ tasks, outcome, onDismissOutcome, onOpenSettings, onFocusBrowser }: PlatformWriteBannersProps) {
  const { t } = useTranslation();
  const [focusing, setFocusing] = useState(false);
  const [focusError, setFocusError] = useState<string | null>(null);
  // 换了一条在途尝试：上一条留下的切换失败提示不再相关
  const activeAttemptId = tasks.activeAttempt?.id ?? null;
  useEffect(() => {
    setFocusError(null);
  }, [activeAttemptId]);
  const focusBrowser = async () => {
    if (!onFocusBrowser || focusing) return;
    setFocusing(true);
    setFocusError(null);
    try {
      await onFocusBrowser();
    } catch (e) {
      setFocusError(writeErrorText(e, (key, options) => t(key, options)));
    } finally {
      setFocusing(false);
    }
  };
  const openScopes = openBreakerScopes(tasks.breaker);
  const attempt = tasks.activeAttempt;
  const inFlight = attempt !== null && isAttemptInFlight(attempt.status);
  if (openScopes.length === 0 && !inFlight && outcome === null) return null;

  return (
    <div className="mx-6 mt-3 space-y-2">
      {openScopes.map((scope) => {
        const state = scope === 'send' ? tasks.breaker?.send : tasks.breaker?.page_write;
        const reason = breakerReasonText(t, state);
        return (
          <div key={scope} className={`flex items-start gap-3 rounded-lg border px-4 py-3 text-sm ${TONE_BANNER.bad}`}>
            <ShieldOff className="mt-0.5 h-4 w-4 shrink-0 text-bad" />
            <div className="min-w-0 flex-1">
              <div className="font-medium text-ink">{t('breaker.bannerOpen', { scope: t(breakerLabelKey(scope)) })}</div>
              {reason ? <div className="text-ink-2">{t('breaker.reason', { reason, time: formatTime(state?.tripped_at) })}</div> : null}
            </div>
            <button type="button" onClick={onOpenSettings} className="shrink-0 rounded-md border border-border bg-panel px-2 py-1 text-xs text-ink-2 hover:bg-hover">
              {t('breaker.goToSettings')}
            </button>
          </div>
        );
      })}
      {inFlight && attempt ? (
        <div className={`flex items-start gap-3 rounded-lg border px-4 py-3 text-sm ${TONE_BANNER.accent}`}>
          <LoaderCircle className="mt-0.5 h-4 w-4 shrink-0 animate-spin text-accent" />
          <div className="min-w-0 flex-1">
            <div className="font-medium text-ink">
              {t('write.banner.inFlight', {
                target: attemptTarget(attempt),
                action: t(actionLabelKey(attempt.action), { defaultValue: attempt.action }),
                channel: t(channelLabelKey(attempt.channel), { defaultValue: attempt.channel }),
              })}
            </div>
            <div className="text-ink-2">{t('write.banner.supervise')}</div>
            {onFocusBrowser && runsInBrowser(attempt.channel) ? (
              <div className="mt-1.5 flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  disabled={focusing}
                  onClick={() => void focusBrowser()}
                  title={t('write.focus.title')}
                  className="inline-flex items-center gap-1.5 rounded-md border border-border bg-panel px-2 py-1 text-xs text-ink-2 hover:bg-hover disabled:cursor-not-allowed disabled:opacity-50"
                >
                  {focusing ? <LoaderCircle className="h-3 w-3 animate-spin" /> : <ExternalLink className="h-3 w-3" />}
                  {t('write.focus.label')}
                </button>
                {focusError ? <span className="text-xs text-bad">{focusError}</span> : null}
              </div>
            ) : null}
          </div>
        </div>
      ) : null}
      {outcome ? (
        <div className={`flex items-start gap-3 rounded-lg border px-4 py-3 text-sm ${TONE_BANNER[outcomeTone(outcome.status)]}`}>
          <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-ink-2" />
          <div className="min-w-0 flex-1">
            <div className="font-medium text-ink">{t('write.banner.title', { target: outcomeTarget(outcome), status: t(outcomeLabelKey(outcome.status), { defaultValue: outcome.status }) })}</div>
            {outcome.attempt ? (
              <div className="mt-0.5 flex flex-wrap items-center gap-1.5 text-xs text-ink-3">
                <span className={`rounded-full px-2 py-0.5 font-medium ${TONE_BADGE.muted}`}>{t(actionLabelKey(outcome.attempt.action))}</span>
                <span className={`rounded-full px-2 py-0.5 font-medium ${TONE_BADGE.muted}`}>{t(channelLabelKey(outcome.attempt.channel))}</span>
                {outcome.attempt.result ? <span className={`rounded-full px-2 py-0.5 font-medium ${TONE_BADGE.warn}`}>{t(`write.attemptResult.${outcome.attempt.result}`, { defaultValue: outcome.attempt.result })}</span> : null}
                {outcome.attempt.error_code ? <span className="font-mono">{outcome.attempt.error_code}</span> : null}
              </div>
            ) : null}
            {outcome.warnings.length > 0 ? (
              <ul className="mt-1 list-disc pl-4 text-xs text-warn">
                {outcome.warnings.map((warning, index) => (
                  <li key={index}>{warning}</li>
                ))}
              </ul>
            ) : null}
          </div>
          <button type="button" onClick={onDismissOutcome} className="shrink-0 rounded p-0.5 text-ink-3 hover:bg-hover hover:text-ink" title={t('common.close')}>
            <X className="h-4 w-4" />
          </button>
        </div>
      ) : null}
    </div>
  );
}
