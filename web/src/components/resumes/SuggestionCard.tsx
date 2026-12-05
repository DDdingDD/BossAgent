// 建议卡片（PRD F-07-02 / F-07-04）：`S<n>` · 类型 · 风险 · 决定 · 对应 JD 原文 · 简历原文 / 生效文本 · 绑定 `[P-n]`（点击定位档案项）。
// 操作：接受 / 拒绝 / 撤销 / 编辑 / 重新绑定 /「我确认这段经历属实」。决定先记在本地（LocalChange），保存时整单提交；
// 能否接受由 resumes/suggestions.ts 的 approveBlocker 判断（与服务端规则一致），不能接受时按钮禁用并说明原因。

import { useTranslation } from 'react-i18next';
import { Pencil, RefreshCw, ShieldCheck } from 'lucide-react';
import { BUTTON, CHIP, PRIMARY } from '../../profile/styles';
import { approveBlocker, effectiveDecision, effectiveText, itemRef, riskTone, showsEdited, type LocalChange } from '../../resumes/suggestions';
import type { SuggestionDecision, SuggestionItem } from '../../types';

const RISK_TONE_CLASS = { ok: 'bg-ok-soft text-ok', warn: 'bg-warn-soft text-warn', bad: 'bg-bad-soft text-bad' } as const;

function decisionClass(decision: SuggestionDecision): string {
  if (decision === 'approved') return RISK_TONE_CLASS.ok;
  if (decision === 'rejected') return RISK_TONE_CLASS.bad;
  return CHIP;
}

interface SuggestionCardProps {
  item: SuggestionItem;
  change: LocalChange | undefined;
  /** 服务端拒绝保存时指向的条目（高亮）。 */
  flagged: boolean;
  busy: boolean;
  onDecision: (item: SuggestionItem, decision: SuggestionDecision) => void;
  onEdit: (item: SuggestionItem) => void;
  onRebind: (item: SuggestionItem) => void;
  onConfirmFact: (item: SuggestionItem) => void;
  /** 能定位到保存这份建议的对话（「我确认这段经历属实」需要它做来源）。 */
  canConfirmFact: boolean;
  /** 点击绑定芯片 `[P-n]`：切到档案页定位。 */
  onProfileRef: (id: number) => void;
}

export function SuggestionCard({ item, change, flagged, busy, onDecision, onEdit, onRebind, onConfirmFact, canConfirmFact, onProfileRef }: SuggestionCardProps) {
  const { t } = useTranslation();
  const decision = effectiveDecision(item, change);
  const blocker = approveBlocker(item, change);
  const edited = showsEdited(item, change);
  const text = effectiveText(item, change);
  const tone = riskTone(item.risk);

  return (
    <li className={`rounded-lg border bg-panel p-3 ${flagged ? 'border-bad' : decision === 'approved' ? 'border-ok/60' : 'border-border'}`}>
      <div className="flex flex-wrap items-center gap-1.5">
        <span className="font-mono text-xs text-accent">{itemRef(item)}</span>
        <span className={CHIP}>{t(`resume.review.action.${item.action}`, { defaultValue: item.action })}</span>
        <span className={`rounded-full px-2 py-0.5 text-xs ${RISK_TONE_CLASS[tone]}`}>{t(`resume.review.risk.${item.risk}`, { defaultValue: item.risk })}</span>
        <span className={`rounded-full px-2 py-0.5 text-xs ${decisionClass(decision)}`}>{t(`resume.review.decision.${decision}`, { defaultValue: decision })}</span>
        {edited ? <span className="rounded-full bg-accent-soft px-2 py-0.5 text-xs text-accent">{t('resume.review.edited')}</span> : null}
      </div>

      {item.jd_quote ? (
        <blockquote className="mt-2 border-l-2 border-border pl-2 text-xs text-ink-3">
          <span className="text-ink-2">{t('resume.review.jdQuote')}</span>「{item.jd_quote}」
        </blockquote>
      ) : null}

      {item.original ? (
        <div className="mt-2">
          <div className="text-xs text-ink-3">{t('resume.review.original')}</div>
          <div className="whitespace-pre-wrap text-sm text-ink-2">{item.original}</div>
        </div>
      ) : null}

      <div className="mt-2 whitespace-pre-wrap text-sm text-ink">{text}</div>

      {item.profile_refs.length > 0 ? (
        <div className="mt-2 flex flex-wrap items-center gap-1">
          <span className="text-xs text-ink-3">{t('resume.review.bindings')}</span>
          {item.profile_refs.map((ref, index) => (
            <button key={ref} type="button" onClick={() => onProfileRef(item.profile_item_ids[index])} className={`${CHIP} font-mono text-accent hover:border-accent`} title={t('resume.focus.locate')}>
              {ref}
            </button>
          ))}
        </div>
      ) : (
        <div className="mt-2 text-xs text-ink-3">{t('resume.review.noBindings')}</div>
      )}

      {blocker && decision !== 'rejected' ? <div className="mt-2 text-xs text-warn">{t(`resume.review.cantApprove.${blocker}`)}</div> : null}

      <div className="mt-3 flex flex-wrap items-center gap-1.5">
        {decision !== 'approved' ? (
          <button type="button" disabled={busy || blocker !== null} onClick={() => onDecision(item, 'approved')} className={PRIMARY} title={blocker ? t(`resume.review.cantApprove.${blocker}`) : undefined}>
            {t('resume.review.approve')}
          </button>
        ) : null}
        {decision !== 'rejected' ? (
          <button type="button" disabled={busy} onClick={() => onDecision(item, 'rejected')} className={BUTTON}>
            {t('resume.review.reject')}
          </button>
        ) : null}
        {decision !== 'pending' ? (
          <button type="button" disabled={busy} onClick={() => onDecision(item, 'pending')} className={BUTTON}>
            {t('resume.review.undo')}
          </button>
        ) : null}
        <button type="button" disabled={busy} onClick={() => onEdit(item)} className={BUTTON}>
          <Pencil className="h-3.5 w-3.5" />
          {t('resume.review.edit')}
        </button>
        {item.risk !== 'avoid' ? (
          <>
            <button type="button" disabled={busy} onClick={() => onRebind(item)} className={BUTTON}>
              <RefreshCw className="h-3.5 w-3.5" />
              {t('resume.review.rebind')}
            </button>
            {decision !== 'approved' ? (
              <button type="button" disabled={busy || !canConfirmFact} onClick={() => onConfirmFact(item)} className={BUTTON} title={canConfirmFact ? undefined : t('resume.review.confirmFact.noSource')}>
                <ShieldCheck className="h-3.5 w-3.5" />
                {t('resume.review.confirmFact.label')}
              </button>
            ) : null}
          </>
        ) : null}
      </div>
    </li>
  );
}
