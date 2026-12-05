// 档案项卡片（PRD F-03-04 / AC-03-3）：`[P-id]` · 类型 · 标题（技能带熟练度）· 详情摘要 · 原文引用（点击在原文抽屉高亮）·
// 来源（简历 vN / 手动 / 对话，含合并 / 拆分来源）· 录入时间；操作随状态变化：
// 待确认 → 编辑 / 确认 / 拒绝 / 拆分；已确认 → 编辑 / 拒绝；已拒绝 → 编辑 / 恢复。
// 对话来源的项多一个「查看来源消息」（PRD F-07-04）：切到保存那条建议的会话并高亮工具卡片。

import { useTranslation } from 'react-i18next';
import { MessageSquare } from 'lucide-react';
import { detailLines, detailYears, sourceKey } from '../../profile/display';
import { conversationSourceOf } from '../../resumes/suggestions';
import { BUTTON, CHIP } from '../../profile/styles';
import type { ProfileItem } from '../../types';
import { formatTime } from '../../util';

interface ProfileItemCardProps {
  item: ProfileItem;
  /** 待确认 Tab 可多选同类型项做合并。 */
  selectable: boolean;
  selected: boolean;
  busy: boolean;
  onToggleSelect: (id: number) => void;
  onEdit: (item: ProfileItem) => void;
  onConfirm: (item: ProfileItem) => void;
  onReject: (item: ProfileItem) => void;
  onRestore: (item: ProfileItem) => void;
  onSplit: (item: ProfileItem) => void;
  onShowQuote: (item: ProfileItem) => void;
  /** 对话来源项的「查看来源消息」；不传则不显示该按钮。 */
  onShowSource?: (item: ProfileItem) => void;
}

export function ProfileItemCard({
  item,
  selectable,
  selected,
  busy,
  onToggleSelect,
  onEdit,
  onConfirm,
  onReject,
  onRestore,
  onSplit,
  onShowQuote,
  onShowSource,
}: ProfileItemCardProps) {
  const { t } = useTranslation();
  const lines = detailLines(item.detail);
  const years = detailYears(item.detail);
  const origin = item.source_ref;
  const mergedFrom = Array.isArray(origin?.merged_from) ? (origin.merged_from as unknown[]).filter((v) => typeof v === 'number') : [];
  const splitFrom = typeof origin?.split_from === 'number' ? origin.split_from : null;
  const source = item.source === 'conversation' ? conversationSourceOf(item) : null;

  return (
    <li className={`rounded-lg border bg-panel p-3 ${selected ? 'border-accent' : 'border-border'}`}>
      <div className="flex items-start gap-2">
        {selectable ? (
          <input
            type="checkbox"
            checked={selected}
            onChange={() => onToggleSelect(item.id)}
            aria-label={t('resume.items.select')}
            className="mt-1.5 accent-accent"
          />
        ) : null}
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-1.5">
            <span className="font-mono text-xs text-accent">{item.ref}</span>
            <span className={CHIP}>{t(`resume.items.kind.${item.kind}`, { defaultValue: item.kind })}</span>
            {item.proficiency ? <span className="rounded-full bg-accent-soft px-2 py-0.5 text-xs text-accent">{item.proficiency}</span> : null}
          </div>
          <div className="mt-1 break-words text-sm font-medium text-ink">{item.label}</div>
          {years !== null ? <div className="mt-1 text-sm text-ink-2">{t('resume.items.years', { n: years })}</div> : null}
          {lines.length > 0 ? (
            <ul className="mt-1 space-y-0.5 text-sm text-ink-2">
              {lines.slice(0, 6).map((line, index) => (
                <li key={index} className="break-words">
                  {lines.length > 1 || years !== null ? <>· {line}</> : line}
                </li>
              ))}
            </ul>
          ) : null}
          {lines.length > 6 ? <div className="mt-0.5 text-xs text-ink-3">+{lines.length - 6}</div> : null}
          {item.source_quote ? (
            <button
              type="button"
              onClick={() => onShowQuote(item)}
              title={t('resume.items.sourceQuote')}
              className="mt-2 line-clamp-2 w-full rounded-md border-l-2 border-border bg-canvas px-2 py-1 text-left text-xs text-ink-3 hover:border-accent hover:text-ink-2"
            >
              {item.source_quote}
            </button>
          ) : null}
          <div className="mt-2 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-xs text-ink-3">
            <span>{t(`resume.items.source.${sourceKey(item)}`, { version: item.resume_version ?? '?' })}</span>
            {mergedFrom.length > 0 ? <span>{t('resume.items.sourceMerged', { ids: mergedFrom.map((id) => `[P-${id}]`).join(' ') })}</span> : null}
            {splitFrom !== null ? <span>{t('resume.items.sourceSplit', { ref: `[P-${splitFrom}]` })}</span> : null}
            <span>· {t('resume.items.created', { time: formatTime(item.created_at) })}</span>
          </div>
        </div>
      </div>
      <div className="mt-2 flex flex-wrap items-center gap-1.5">
        <button type="button" disabled={busy} onClick={() => onEdit(item)} className={BUTTON}>
          {t('resume.items.edit')}
        </button>
        {item.status === 'pending' ? (
          <>
            <button type="button" disabled={busy} onClick={() => onConfirm(item)} className={BUTTON}>
              {t('resume.items.confirm')}
            </button>
            <button type="button" disabled={busy} onClick={() => onSplit(item)} className={BUTTON}>
              {t('resume.items.split')}
            </button>
          </>
        ) : null}
        {item.status === 'rejected' ? (
          <button type="button" disabled={busy} onClick={() => onRestore(item)} className={BUTTON}>
            {t('resume.items.restore')}
          </button>
        ) : (
          <button type="button" disabled={busy} onClick={() => onReject(item)} className={BUTTON}>
            {t('resume.items.reject')}
          </button>
        )}
        {onShowSource && item.source === 'conversation' ? (
          <button
            type="button"
            disabled={busy || !source}
            onClick={() => onShowSource(item)}
            title={source ? t('resume.items.sourceJump') : t('resume.items.sourceJumpMissing')}
            className={BUTTON}
          >
            <MessageSquare className="h-3.5 w-3.5" />
            {t('resume.items.sourceJump')}
          </button>
        ) : null}
      </div>
    </li>
  );
}
