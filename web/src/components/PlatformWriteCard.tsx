// 平台写确认卡片（M4，PRD F-10-04…08；ARCH §8.5、§9.4、§10.2）：由 ConfirmationCard 在 action ∈ send_* 时渲染。
// 与普通确认卡片的差别：目标必须是单个岗位（公司 · 职位 + 平台岗位标识是否对齐）、通道可见、明示「这将真实发送到 BOSS」；
// send_message 的全文可编辑——「编辑并重新预览」用新文本重新预览，服务端把本票据置 rejected(superseded) 并出新票；
// 界面发起的票据批准后由界面直接执行（ADR-015），Agent 发起的批准后仍是通知 Agent 重放。执行结论在顶部横幅显示。
// 页面通道的票据另带「在浏览器中查看」（M4b）：批准前把方向专属 Chrome 的聊天页切到前台；切换期间其余按钮暂不可点。

import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Briefcase, Check, ExternalLink, LoaderCircle, Pencil, RefreshCw, ShieldAlert, X } from 'lucide-react';
import { ticketPhase } from '../chat/confirmationPreview';
import {
  MAX_MESSAGE_CHARS,
  TONE_BADGE,
  actionLabelKey,
  canEditTicket,
  channelLabelKey,
  charCount,
  parseWriteTarget,
  runsInBrowser,
  ticketChannel,
  ticketText,
  validateOutgoing,
  writeErrorText,
} from '../messaging/write';
import type { Ticket } from '../types';
import { formatTime } from '../util';
import { TICKET_STATUS_STYLE, remainingText, useRemainingSeconds } from './confirmationUi';

const BUTTON = 'inline-flex items-center gap-1.5 rounded-md border border-border px-3 py-1.5 text-sm font-medium text-ink-2 hover:bg-hover disabled:cursor-not-allowed disabled:opacity-50';
const PRIMARY = 'inline-flex items-center gap-1.5 rounded-md bg-bad px-3 py-1.5 text-sm font-medium text-white hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-50';

export interface PlatformWriteCardProps {
  ticket: Ticket;
  busy: boolean;
  disabled: boolean;
  /** 界面发起：批准后直接执行；Agent 发起：批准后通知 Agent 重放。 */
  origin: 'ui' | 'agent';
  onApprove: (ticket: Ticket) => void;
  onReject: (ticket: Ticket) => void;
  onRetry: (ticket: Ticket) => void;
  /** 「编辑并重新预览」（仅 send_message）：服务端作废本票据并出新票，新票据仍需批准。 */
  onRepreview?: (ticket: Ticket, text: string) => Promise<void>;
  /** 「在浏览器中查看」（仅页面通道）：把方向专属 Chrome 的聊天页标签带到前台；失败只提示。 */
  onFocusBrowser?: () => Promise<void>;
  /** 点击卡片上的岗位：切到岗位页并打开它的抽屉。 */
  onOpenJob?: (jobId: number) => void;
}

export function PlatformWriteCard({ ticket, busy, disabled, origin, onApprove, onReject, onRetry, onRepreview, onFocusBrowser, onOpenJob }: PlatformWriteCardProps) {
  const { t } = useTranslation();
  const remaining = useRemainingSeconds(ticket.expires_at);
  const phase = ticketPhase(ticket.status, remaining);
  const pending = phase === 'pending';
  const retryable = phase === 'approved';
  const target = parseWriteTarget(ticket.preview.target) ?? { company: '', title: '', aligned: false };
  const channel = ticketChannel(ticket);
  const editable = canEditTicket(ticket);
  const original = ticketText(ticket) ?? '';
  // null = 未编辑；换了票据（重新预览出新票）时丢弃草稿与错误
  const [draft, setDraft] = useState<string | null>(null);
  const [repreviewing, setRepreviewing] = useState(false);
  const [focusing, setFocusing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    setDraft(null);
    setError(null);
  }, [ticket.id]);
  // 切换窗口期间其余按钮暂不可点：平台写与「切到浏览器窗口」抢的是同一把浏览器锁
  const actionsDisabled = disabled || focusing;

  const text = draft ?? original;
  const validation = editable ? validateOutgoing(text) : null;
  const dirty = validation?.ok === true && draft !== null && validation.text !== original.trim();
  const repreview = async () => {
    if (!onRepreview || !validation?.ok || !dirty || repreviewing) return;
    setRepreviewing(true);
    setError(null);
    try {
      await onRepreview(ticket, validation.text);
    } catch (e) {
      setError(writeErrorText(e, (key, options) => t(key, options)));
    } finally {
      setRepreviewing(false);
    }
  };
  const focusBrowser = async () => {
    if (!onFocusBrowser || focusing) return;
    setFocusing(true);
    setError(null);
    try {
      await onFocusBrowser();
    } catch (e) {
      setError(writeErrorText(e, (key, options) => t(key, options)));
    } finally {
      setFocusing(false);
    }
  };

  return (
    <div className={`rounded-xl border p-4 shadow-sm ${pending ? 'border-bad/50 bg-bad-soft/30' : 'border-border bg-panel'}`}>
      <div className="flex items-center gap-2">
        <ShieldAlert className={`h-4 w-4 ${pending ? 'text-bad' : 'text-ink-3'}`} />
        <span className="text-xs text-ink-3">{t('write.card.title')}</span>
        <span className={`ml-auto rounded-full px-2 py-0.5 text-xs font-medium ${TICKET_STATUS_STYLE[phase] ?? TICKET_STATUS_STYLE.pending}`}>{t(`chat.confirmStatus.${phase}`)}</span>
      </div>
      <div className="mt-2 text-base font-semibold text-ink">{ticket.preview.title}</div>
      <div className="mt-2 flex flex-wrap items-center gap-1.5 text-xs">
        <span className={`rounded-full px-2 py-0.5 font-medium ${TONE_BADGE.accent}`}>{t(actionLabelKey(ticket.action))}</span>
        <span className={`rounded-full px-2 py-0.5 font-medium ${TONE_BADGE.muted}`}>{t(channelLabelKey(channel))}</span>
        <span className={`rounded-full px-2 py-0.5 font-medium ${TONE_BADGE[target.aligned ? 'ok' : 'warn']}`}>
          {t(target.aligned ? 'write.card.aligned' : 'write.card.unaligned')}
        </span>
        {onOpenJob && typeof ticket.job_id === 'number' ? (
          <button type="button" onClick={() => onOpenJob(ticket.job_id as number)} className="ml-auto inline-flex items-center gap-1 text-accent hover:underline" title={t('chat.card.openJob')}>
            <Briefcase className="h-3 w-3" />
            {t('write.card.openJob')}
          </button>
        ) : null}
      </div>

      {editable ? (
        <div className="mt-3">
          <div className="text-xs text-ink-3">{t('write.card.messageText')}</div>
          {pending ? (
            <>
              <textarea
                value={text}
                onChange={(event) => setDraft(event.target.value)}
                rows={3}
                aria-label={t('write.card.messageText')}
                className="mt-1 w-full resize-y rounded-md border border-border bg-canvas px-2 py-1.5 text-sm text-ink placeholder:text-ink-3"
              />
              <div className="mt-1 flex items-center justify-between gap-2 text-xs">
                <span className={validation?.ok ? 'text-ink-3' : 'text-bad'}>
                  {validation?.ok ? t('write.card.chars', { n: charCount(text), max: MAX_MESSAGE_CHARS }) : t(`write.validate.${validation?.issue ?? 'empty'}`, { max: MAX_MESSAGE_CHARS })}
                </span>
                {onRepreview ? (
                  <button type="button" disabled={actionsDisabled || repreviewing || !dirty} onClick={() => void repreview()} className={BUTTON}>
                    {repreviewing ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <Pencil className="h-3.5 w-3.5" />}
                    {t('write.card.repreview')}
                  </button>
                ) : null}
              </div>
            </>
          ) : (
            <pre className="mt-1 whitespace-pre-wrap break-words rounded-md border border-border bg-canvas p-2 font-sans text-sm text-ink-2">{text}</pre>
          )}
        </div>
      ) : (
        <p className="mt-3 text-sm text-ink-2">{ticket.preview.impact}</p>
      )}

      {ticket.preview.warnings.length > 0 ? (
        <ul className="mt-2 list-disc pl-4 text-xs text-warn">
          {ticket.preview.warnings.map((warning, index) => (
            <li key={index}>{warning}</li>
          ))}
        </ul>
      ) : null}
      <div className="mt-2 rounded-md border border-bad/40 bg-bad-soft px-2.5 py-1.5 text-xs font-medium text-bad">{t('write.card.realSend')}</div>
      <div className="mt-1 text-xs text-ink-3">
        {t('write.card.expires', { time: formatTime(ticket.expires_at) })}
        {remainingText(remaining, pending)}
      </div>
      {retryable && origin === 'agent' ? <p className="mt-2 text-xs text-accent">{t('chat.card.approvedWaiting')}</p> : null}
      {phase === 'expired' ? <p className="mt-2 text-xs text-warn">{t('chat.card.expired')}</p> : null}
      {ticket.reject_reason ? <div className="mt-2 text-xs text-bad">{ticket.reject_reason === 'superseded' ? t('write.card.superseded') : ticket.reject_reason}</div> : null}
      {error ? <div className="mt-2 text-xs text-bad">{error}</div> : null}

      <div className="mt-3 flex gap-2">
        {pending ? (
          <>
            <button type="button" disabled={actionsDisabled} onClick={() => onApprove(ticket)} className={PRIMARY}>
              {busy ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <Check className="h-3.5 w-3.5" />}
              {t(origin === 'ui' ? 'write.card.approveSend' : 'write.card.approve')}
            </button>
            <button type="button" disabled={actionsDisabled} onClick={() => onReject(ticket)} className={BUTTON}>
              <X className="h-3.5 w-3.5" />
              {t('chat.confirmReject')}
            </button>
          </>
        ) : null}
        {retryable ? (
          <button type="button" disabled={actionsDisabled} onClick={() => onRetry(ticket)} className={BUTTON}>
            {busy ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <RefreshCw className="h-3.5 w-3.5" />}
            {t(origin === 'ui' ? 'write.card.retryExecute' : 'chat.confirmRetry')}
          </button>
        ) : null}
        {onFocusBrowser && runsInBrowser(channel) && (pending || retryable) ? (
          <button type="button" disabled={actionsDisabled} onClick={() => void focusBrowser()} className={BUTTON} title={t('write.focus.title')}>
            {focusing ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <ExternalLink className="h-3.5 w-3.5" />}
            {t('write.focus.label')}
          </button>
        ) : null}
      </div>
      {origin === 'ui' && pending ? <p className="mt-1.5 text-xs text-ink-3">{t('write.card.uiHint')}</p> : null}
    </div>
  );
}
