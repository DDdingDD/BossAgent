// 两阶段确认卡片（ARCH §8.5）：pending → 批准 / 拒绝；批准后由页面发送"用户已批准 + 票据 id"提示词触发重放。
// M4：平台写动作（send_greeting / send_message / exchange_wechat）改由 PlatformWriteCard 渲染——目标、通道、
//「真实发送」红线与可编辑全文都在那张卡片上；其余动作仍走下面的通用参数卡片。

import { useTranslation } from 'react-i18next';
import { Check, LoaderCircle, RefreshCw, ShieldAlert, X } from 'lucide-react';
import { isPlatformWriteAction } from '../messaging/write';
import type { Ticket } from '../types';
import { formatTime, prettyJson } from '../util';
import { PlatformWriteCard } from './PlatformWriteCard';
import { TICKET_STATUS_STYLE, remainingText, useRemainingSeconds } from './confirmationUi';
export { TICKET_STATUS_STYLE };

export interface ConfirmationCardProps {
  ticket: Ticket;
  busy: boolean;
  disabled: boolean;
  onApprove: (ticket: Ticket) => void;
  onReject: (ticket: Ticket) => void;
  onRetry: (ticket: Ticket) => void;
  /** 平台写票据的来源（M4）：界面发起的批准后直接执行，Agent 发起的批准后通知重放。 */
  writeOrigin?: 'ui' | 'agent';
  /** 平台写票据「编辑并重新预览」（仅 send_message，M4）。 */
  onRepreview?: (ticket: Ticket, text: string) => Promise<void>;
  /** 平台写卡片「在浏览器中查看」（仅页面通道，M4b）。 */
  onFocusBrowser?: () => Promise<void>;
}

export function ConfirmationCard(props: ConfirmationCardProps) {
  const { writeOrigin = 'agent', onRepreview, onFocusBrowser } = props;
  if (isPlatformWriteAction(props.ticket.action)) {
    return <PlatformWriteCard ticket={props.ticket} busy={props.busy} disabled={props.disabled} origin={writeOrigin} onApprove={props.onApprove} onReject={props.onReject} onRetry={props.onRetry} onRepreview={onRepreview} onFocusBrowser={onFocusBrowser} />;
  }
  return <GenericConfirmationCard {...props} />;
}

function PreviewValue({ value }: { value: unknown }) {
  if (value === null || value === undefined || value === '') return <span className="text-ink-3">-</span>;
  if (typeof value === 'string' || typeof value === 'number' || typeof value === 'boolean') return <span>{String(value)}</span>;
  return <pre className="overflow-x-auto rounded bg-panel/80 p-2 font-mono text-xs">{prettyJson(value)}</pre>;
}

function GenericConfirmationCard({ ticket, busy, disabled, onApprove, onReject, onRetry }: ConfirmationCardProps) {
  const { t } = useTranslation();
  const remaining = useRemainingSeconds(ticket.expires_at);
  const expired = ticket.status === 'expired' || remaining === 0;
  const pending = ticket.status === 'pending' && !expired;
  const retryable = ticket.status === 'approved' && !expired;

  return (
    <div className={`rounded-xl border p-4 shadow-sm ${pending ? 'border-warn/50 bg-warn-soft/40' : 'border-border bg-panel'}`}>
      <div className="flex items-center gap-2">
        <ShieldAlert className={`h-4 w-4 ${pending ? 'text-warn' : 'text-ink-3'}`} />
        <span className="text-xs text-ink-3">{t('chat.confirmationTitle')}</span>
        <span className={`ml-auto rounded-full px-2 py-0.5 text-xs font-medium ${TICKET_STATUS_STYLE[ticket.status] ?? TICKET_STATUS_STYLE.pending}`}>{t(`chat.confirmStatus.${ticket.status}`)}</span>
      </div>
      <div className="mt-2 text-base font-semibold text-ink">{ticket.preview.title}</div>
      <dl className="mt-3 grid grid-cols-[auto_1fr] gap-x-4 gap-y-2 text-sm">
        <dt className="text-ink-3">action</dt>
        <dd className="font-mono text-xs text-ink-2">{ticket.action}</dd>
        <dt className="text-ink-3">target</dt>
        <dd className="text-ink"><PreviewValue value={ticket.preview.target} /></dd>
        <dt className="text-ink-3">params</dt>
        <dd className="text-ink"><PreviewValue value={ticket.preview.params} /></dd>
        <dt className="text-ink-3">impact</dt>
        <dd className="text-ink-2">{ticket.preview.impact}</dd>
        {ticket.preview.warnings.length > 0 ? (
          <>
            <dt className="text-ink-3">warnings</dt>
            <dd>
              <ul className="list-disc pl-4 text-warn">
                {ticket.preview.warnings.map((warning, index) => <li key={index}>{warning}</li>)}
              </ul>
            </dd>
          </>
        ) : null}
        <dt className="text-ink-3">{t('chat.confirmExpiresAt')}</dt>
        <dd className="text-ink-2">
          {formatTime(ticket.expires_at)}
          {remainingText(remaining, pending)}
        </dd>
      </dl>
      {ticket.reject_reason ? <div className="mt-2 text-xs text-bad">{ticket.reject_reason}</div> : null}
      <div className="mt-3 flex gap-2">
        {pending ? (
          <>
            <button
              type="button"
              disabled={disabled}
              onClick={() => onApprove(ticket)}
              className="inline-flex items-center gap-1.5 rounded-md bg-accent px-3 py-1.5 text-sm font-medium text-white hover:bg-accent-hover disabled:cursor-not-allowed disabled:opacity-50"
            >
              {busy ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <Check className="h-3.5 w-3.5" />}
              {t('chat.confirmApprove')}
            </button>
            <button
              type="button"
              disabled={disabled}
              onClick={() => onReject(ticket)}
              className="inline-flex items-center gap-1.5 rounded-md border border-border px-3 py-1.5 text-sm font-medium text-ink-2 hover:bg-hover disabled:cursor-not-allowed disabled:opacity-50"
            >
              <X className="h-3.5 w-3.5" />
              {t('chat.confirmReject')}
            </button>
          </>
        ) : null}
        {retryable ? (
          <button
            type="button"
            disabled={disabled}
            onClick={() => onRetry(ticket)}
            className="inline-flex items-center gap-1.5 rounded-md border border-border px-3 py-1.5 text-sm font-medium text-ink-2 hover:bg-hover disabled:cursor-not-allowed disabled:opacity-50"
          >
            {busy ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <RefreshCw className="h-3.5 w-3.5" />}
            {t('chat.confirmRetry')}
          </button>
        ) : null}
      </div>
    </div>
  );
}
