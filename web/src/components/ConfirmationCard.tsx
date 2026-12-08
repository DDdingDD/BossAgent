// 两阶段确认卡片（ARCH §8.5）：pending → 批准 / 拒绝；批准后由页面发送"用户已批准 + 票据 id"提示词触发重放。
// M4：平台写动作（send_greeting / send_message / exchange_wechat）改由 PlatformWriteCard 渲染——目标、通道、
//「真实发送」红线与可编辑全文都在那张卡片上；其余动作走下面的通用卡片。
// M6：通用卡片的内容由 chat/confirmationPreview.ts 整理（一句本地化摘要、目标行、关键字段、逐项列表，其余参数折叠）；
// 岗位可点击回到岗位抽屉；过期与「已批准待执行」各有说明。票据阶段由 `expires_at` 派生（`ticketPhase`）。

import { Fragment, useMemo } from 'react';
import { useTranslation } from 'react-i18next';
import { Briefcase, Check, LoaderCircle, RefreshCw, ShieldAlert, X } from 'lucide-react';
import { ticketPhase, summarizeTicket } from '../chat/confirmationPreview';
import { TONE_BADGE, isPlatformWriteAction } from '../messaging/write';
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
  /** 点击卡片上的岗位：切到岗位页并打开它的抽屉。 */
  onOpenJob?: (jobId: number) => void;
  /** 平台写票据的来源（M4）：界面发起的批准后直接执行，Agent 发起的批准后通知重放。 */
  writeOrigin?: 'ui' | 'agent';
  /** 平台写票据「编辑并重新预览」（仅 send_message，M4）。 */
  onRepreview?: (ticket: Ticket, text: string) => Promise<void>;
  /** 平台写卡片「在浏览器中查看」（仅页面通道，M4b）。 */
  onFocusBrowser?: () => Promise<void>;
}

export function ConfirmationCard(props: ConfirmationCardProps) {
  const { writeOrigin = 'agent', onRepreview, onFocusBrowser, onOpenJob } = props;
  if (isPlatformWriteAction(props.ticket.action)) {
    return (
      <PlatformWriteCard
        ticket={props.ticket}
        busy={props.busy}
        disabled={props.disabled}
        origin={writeOrigin}
        onApprove={props.onApprove}
        onReject={props.onReject}
        onRetry={props.onRetry}
        onRepreview={onRepreview}
        onFocusBrowser={onFocusBrowser}
        onOpenJob={onOpenJob}
      />
    );
  }
  return <GenericConfirmationCard {...props} />;
}

function GenericConfirmationCard({ ticket, busy, disabled, onApprove, onReject, onRetry, onOpenJob }: ConfirmationCardProps) {
  const { t } = useTranslation();
  const remaining = useRemainingSeconds(ticket.expires_at);
  const phase = ticketPhase(ticket.status, remaining);
  const pending = phase === 'pending';
  const retryable = phase === 'approved';
  const summary = useMemo(() => summarizeTicket(ticket, t), [ticket, t]);
  const rejectText = ticket.reject_reason ? (ticket.reject_reason === 'user_rejected' ? t('chat.card.rejectedUser') : ticket.reject_reason) : null;

  return (
    <div className={`rounded-xl border p-4 shadow-sm ${pending ? 'border-warn/50 bg-warn-soft/40' : 'border-border bg-panel'}`}>
      <div className="flex items-center gap-2">
        <ShieldAlert className={`h-4 w-4 ${pending ? 'text-warn' : 'text-ink-3'}`} />
        <span className="text-xs text-ink-3">{t('chat.confirmationTitle')}</span>
        <span className={`ml-auto rounded-full px-2 py-0.5 text-xs font-medium ${TICKET_STATUS_STYLE[phase] ?? TICKET_STATUS_STYLE.pending}`}>{t(`chat.confirmStatus.${phase}`)}</span>
      </div>
      <div className="mt-2 text-base font-semibold text-ink">{summary.headline}</div>
      {!summary.known ? (
        <div className="mt-1 flex items-baseline gap-2 text-xs">
          <span className="text-ink-3">{t('chat.card.action')}</span>
          <span className="break-all font-mono text-ink-2">{summary.action}</span>
        </div>
      ) : null}

      {summary.targets.length > 0 || summary.jobLabel ? (
        <div className="mt-2 space-y-1 text-sm">
          {summary.targets.map((line) => (
            <div key={line.label} className="flex items-baseline gap-2">
              <span className="shrink-0 text-xs text-ink-3">{line.label}</span>
              <span className="min-w-0 break-words text-ink">{line.value}</span>
            </div>
          ))}
          {summary.jobLabel ? (
            <div className="flex items-baseline gap-2">
              <span className="shrink-0 text-xs text-ink-3">{t('chat.card.job')}</span>
              {summary.jobId !== null && onOpenJob ? (
                <button type="button" onClick={() => onOpenJob(summary.jobId as number)} className="inline-flex min-w-0 items-center gap-1 text-left text-accent hover:underline" title={t('chat.card.openJob')}>
                  <Briefcase className="h-3.5 w-3.5 shrink-0" />
                  <span className="min-w-0 break-words">{summary.jobLabel}</span>
                </button>
              ) : (
                <span className="min-w-0 break-words text-ink">{summary.jobLabel}</span>
              )}
            </div>
          ) : null}
        </div>
      ) : null}

      {summary.fields.length > 0 ? (
        <dl className="mt-3 grid grid-cols-[auto_1fr] gap-x-4 gap-y-1.5 text-sm">
          {summary.fields.map((field) => (
            <Fragment key={field.key}>
              <dt className="text-ink-3">{field.label}</dt>
              <dd className="min-w-0 break-words text-ink">{field.value}</dd>
            </Fragment>
          ))}
        </dl>
      ) : null}

      {summary.rows.length > 0 ? (
        <ul className="mt-3 space-y-1.5">
          {summary.rows.map((row) => (
            <li key={row.key} className="min-w-0 text-sm">
              <div className="flex flex-wrap items-center gap-1.5">
                <span className="min-w-0 break-words text-ink">{row.title}</span>
                {row.tags.map((item, index) => (
                  <span key={`${index}:${item.text}`} className={`rounded-full px-1.5 py-0.5 text-xs font-medium ${TONE_BADGE[item.tone]}`}>{item.text}</span>
                ))}
              </div>
              {row.note ? <div className="mt-0.5 break-words text-xs text-ink-3">{row.note}</div> : null}
            </li>
          ))}
        </ul>
      ) : null}

      <p className="mt-3 text-sm text-ink-2">{ticket.preview.impact}</p>
      {ticket.preview.warnings.length > 0 ? (
        <ul className="mt-2 list-disc pl-4 text-xs text-warn">
          {ticket.preview.warnings.map((warning, index) => (
            <li key={index}>{warning}</li>
          ))}
        </ul>
      ) : null}
      {retryable ? <p className="mt-2 text-xs text-accent">{t('chat.card.approvedWaiting')}</p> : null}
      {phase === 'expired' ? <p className="mt-2 text-xs text-warn">{t('chat.card.expired')}</p> : null}
      {rejectText ? <div className="mt-2 text-xs text-bad">{rejectText}</div> : null}

      <dl className="mt-2 grid grid-cols-[auto_1fr] gap-x-4 text-xs">
        <dt className="text-ink-3">{t('chat.confirmExpiresAt')}</dt>
        <dd className="text-ink-2">
          {formatTime(ticket.expires_at)}
          {remainingText(remaining, pending)}
        </dd>
      </dl>
      {summary.rest ? (
        <details className="mt-2 text-xs">
          <summary className="cursor-pointer select-none text-ink-3">{t(summary.known ? 'chat.card.rest' : 'chat.card.rawParams')}</summary>
          <pre className="mt-1 overflow-x-auto rounded bg-panel/80 p-2 font-mono text-xs text-ink-2">{prettyJson(summary.rest)}</pre>
        </details>
      ) : null}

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
