// 熔断面板（M4，PRD F-09-08 / AC-10-12；ARCH §11.6）：send / page_write 两个 scope 的开闭、原因与时间；
// 「解除」走 POST /api/settings/breaker/reset（审计 breaker.reset → 总线 breaker.reset）。
// 镜像来自全局任务流（task.snapshot + breaker.tripped / breaker.reset），与 health 同源；重启后仍打开的熔断只能在这里解除。

import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { LoaderCircle, ShieldOff } from 'lucide-react';
import { api, errorMessage } from '../../api';
import type { TaskStream } from '../../hooks/useTaskStream';
import { TONE_BADGE, breakerLabelKey } from '../../messaging/write';
import type { BreakerScope } from '../../types';
import { formatTime } from '../../util';

const SCOPES: BreakerScope[] = ['send', 'page_write'];
const BUTTON = 'inline-flex items-center gap-1 rounded-md border border-border bg-panel px-2.5 py-1 text-xs font-medium text-ink-2 hover:bg-hover disabled:cursor-not-allowed disabled:opacity-50';

export function BreakerPanel({ tasks, onNotice }: { tasks: TaskStream; onNotice: (message: string) => void }) {
  const { t } = useTranslation();
  const [busy, setBusy] = useState<BreakerScope | null>(null);
  const [error, setError] = useState<string | null>(null);

  const reset = async (scope: BreakerScope) => {
    if (busy) return;
    setBusy(scope);
    setError(null);
    try {
      const result = await api.settings.breakerReset(scope);
      onNotice(result.was_open ? t('breaker.resetDone', { scope: t(breakerLabelKey(scope)) }) : t('breaker.resetNoop', { scope: t(breakerLabelKey(scope)) }));
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(null);
    }
  };

  return (
    <>
      <p className="text-xs text-ink-3">{t('breaker.panelHint')}</p>
      {error ? <div className="mt-2 text-sm text-bad">{error}</div> : null}
      {tasks.breaker === null ? (
        <p className="mt-2 text-sm text-ink-3">{t('breaker.noSnapshot')}</p>
      ) : (
        <ul className="mt-2 divide-y divide-border rounded-md border border-border text-sm">
          {SCOPES.map((scope) => {
            const state = scope === 'send' ? tasks.breaker?.send : tasks.breaker?.page_write;
            const open = state?.open === true;
            return (
              <li key={scope} className="flex flex-wrap items-center gap-3 px-3 py-2">
                <span className="w-20 shrink-0 font-medium text-ink">{t(breakerLabelKey(scope))}</span>
                <span className={`shrink-0 rounded-full px-2 py-0.5 text-xs font-medium ${TONE_BADGE[open ? 'bad' : 'ok']}`}>{open ? t('breaker.open') : t('breaker.closed')}</span>
                <span className="min-w-0 flex-1 text-xs text-ink-3">
                  {open && state?.reason ? t('breaker.reason', { reason: state.reason, time: formatTime(state.tripped_at) }) : null}
                </span>
                {open ? (
                  <button type="button" disabled={busy !== null} onClick={() => void reset(scope)} className={`${BUTTON} border-bad/40 text-bad hover:bg-bad-soft`}>
                    {busy === scope ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <ShieldOff className="h-3.5 w-3.5" />}
                    {t('breaker.reset')}
                  </button>
                ) : null}
              </li>
            );
          })}
        </ul>
      )}
    </>
  );
}
