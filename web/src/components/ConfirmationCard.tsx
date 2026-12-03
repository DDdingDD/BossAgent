// 两阶段确认卡片（ARCH §8.5）：pending → 批准 / 拒绝；批准后由页面发送"用户已批准 + 票据 id"提示词触发重放。

import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Check, LoaderCircle, RefreshCw, ShieldAlert, X } from 'lucide-react';
import type { Ticket, TicketStatus } from '../types';
import { formatTime, prettyJson } from '../util';

interface ConfirmationCardProps {
  ticket: Ticket;
  busy: boolean;
  disabled: boolean;
  onApprove: (ticket: Ticket) => void;
  onReject: (ticket: Ticket) => void;
  onRetry: (ticket: Ticket) => void;
}

const STATUS_STYLE: Record<TicketStatus, string> = {
  pending: 'bg-warn-soft text-warn',
  approved: 'bg-accent-soft text-accent',
  rejected: 'bg-bad-soft text-bad',
  consumed: 'bg-ok-soft text-ok',
  expired: 'bg-raised text-ink-3',
};

function useRemainingSeconds(expiresAt: string): number | null {
  const [remaining, setRemaining] = useState<number | null>(() => Math.max(0, Math.floor((Date.parse(expiresAt) - Date.now()) / 1000)));
  useEffect(() => {
    const timer = window.setInterval(() => setRemaining(Math.max(0, Math.floor((Date.parse(expiresAt) - Date.now()) / 1000))), 1000);
    return () => window.clearInterval(timer);
  }, [expiresAt]);
  return Number.isNaN(Date.parse(expiresAt)) ? null : remaining;
}

function PreviewValue({ value }: { value: unknown }) {
  if (value === null || value === undefined || value === '') return <span className="text-ink-3">-</span>;
  if (typeof value === 'string' || typeof value === 'number' || typeof value === 'boolean') return <span>{String(value)}</span>;
  return <pre className="overflow-x-auto rounded bg-panel/80 p-2 font-mono text-xs">{prettyJson(value)}</pre>;
}

export function ConfirmationCard({ ticket, busy, disabled, onApprove, onReject, onRetry }: ConfirmationCardProps) {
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
        <span className={`ml-auto rounded-full px-2 py-0.5 text-xs font-medium ${STATUS_STYLE[ticket.status] ?? STATUS_STYLE.pending}`}>{t(`chat.confirmStatus.${ticket.status}`)}</span>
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
          {remaining !== null && ticket.status === 'pending' ? ` (${Math.floor(remaining / 60)}:${String(remaining % 60).padStart(2, '0')})` : ''}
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
