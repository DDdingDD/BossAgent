// 档案项列表（PRD F-03-04）：状态 Tab（待确认 / 已确认 / 已拒绝，带计数）+ 类型筛选 + 卡片列表（游标翻页）
// + 批量入口（合并所选同类型项 / 全部确认）。数据来自 hooks/useProfile；这里只负责布局与事件转发。

import { useTranslation } from 'react-i18next';
import { LoaderCircle } from 'lucide-react';
import { PROFILE_KINDS } from '../../profile/display';
import { BUTTON, PRIMARY, SELECT } from '../../profile/styles';
import type { ProfileList } from '../../hooks/useProfile';
import type { ProfileItem, ProfileStatus } from '../../types';
import { ProfileItemCard } from './ProfileItemCard';

export interface CardActions {
  onEdit: (item: ProfileItem) => void;
  onConfirm: (item: ProfileItem) => void;
  onReject: (item: ProfileItem) => void;
  onRestore: (item: ProfileItem) => void;
  onSplit: (item: ProfileItem) => void;
  onShowQuote: (item: ProfileItem) => void;
}

interface ProfileItemListProps {
  list: ProfileList;
  tab: ProfileStatus;
  onTabChange: (tab: ProfileStatus) => void;
  /** 空串 = 全部类型。 */
  kind: string;
  onKindChange: (kind: string) => void;
  /** 待确认 Tab 里勾选的 id（用于合并）。 */
  selected: number[];
  onToggleSelect: (id: number) => void;
  /** 合并所选（父组件校验同类型 ≥ 2 并打开编辑器）。 */
  onMerge: () => void;
  onConfirmAll: () => void;
  busyIds: ReadonlySet<number>;
  card: CardActions;
}

const TABS: ProfileStatus[] = ['pending', 'confirmed', 'rejected'];

export function ProfileItemList({ list, tab, onTabChange, kind, onKindChange, selected, onToggleSelect, onMerge, onConfirmAll, busyIds, card }: ProfileItemListProps) {
  const { t } = useTranslation();
  const countOf = (status: ProfileStatus) => (list.counts ? list.counts[status] : 0);
  const selectable = tab === 'pending';
  const selectedItems = list.items.filter((item) => selected.includes(item.id));
  const kindMismatch = selectedItems.length >= 2 && selectedItems.some((item) => item.kind !== selectedItems[0].kind);
  const mergeable = selectedItems.length >= 2 && !kindMismatch;

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex flex-wrap items-center gap-2 border-b border-border px-4 py-2">
        <div className="flex items-center gap-1" role="tablist">
          {TABS.map((status) => (
            <button
              key={status}
              type="button"
              role="tab"
              aria-selected={tab === status}
              onClick={() => onTabChange(status)}
              className={`rounded-md px-2 py-1 text-xs ${tab === status ? 'bg-accent-soft font-medium text-accent' : 'text-ink-2 hover:bg-hover hover:text-ink'}`}
            >
              {t(`resume.items.tab.${status}`)} ({countOf(status)})
            </button>
          ))}
        </div>
        {list.loading ? <LoaderCircle className="h-3.5 w-3.5 animate-spin text-ink-3" aria-label={t('common.loading')} /> : null}
        <select value={kind} onChange={(event) => onKindChange(event.target.value)} className={`${SELECT} ml-auto`} aria-label={t('resume.items.kindFilter')}>
          <option value="">{t('resume.items.allKinds')}</option>
          {PROFILE_KINDS.map((key) => (
            <option key={key} value={key}>
              {t(`resume.items.kind.${key}`)}
            </option>
          ))}
        </select>
        {selectable ? (
          <>
            <button
              type="button"
              disabled={!mergeable}
              onClick={onMerge}
              title={kindMismatch ? t('resume.items.mergeKindMismatch') : t('resume.items.mergeHint')}
              className={BUTTON}
            >
              {t('resume.items.merge', { n: selectedItems.length })}
            </button>
            <button type="button" disabled={countOf('pending') === 0} onClick={onConfirmAll} className={PRIMARY}>
              {t('resume.items.confirmAll', { n: countOf('pending') })}
            </button>
          </>
        ) : null}
      </div>

      {list.error ? <div className="mx-4 mt-3 rounded-lg border border-bad/40 bg-bad-soft px-3 py-2 text-sm text-bad">{t('resume.items.loadFailed', { message: list.error })}</div> : null}

      {list.items.length === 0 ? (
        <div className="flex flex-1 flex-col items-center justify-center gap-1 px-6 text-center">
          <div className="text-sm text-ink-2">{t('resume.items.empty')}</div>
          {tab === 'pending' ? <div className="text-xs text-ink-3">{t('resume.items.emptyPendingHint')}</div> : null}
        </div>
      ) : (
        <ul className="min-h-0 flex-1 space-y-2 overflow-y-auto px-4 py-3">
          {list.items.map((item) => (
            <ProfileItemCard
              key={item.id}
              item={item}
              selectable={selectable}
              selected={selected.includes(item.id)}
              busy={busyIds.has(item.id)}
              onToggleSelect={onToggleSelect}
              {...card}
            />
          ))}
        </ul>
      )}

      {list.nextCursor !== null && list.items.length > 0 ? (
        <div className="border-t border-border px-4 py-2">
          <button type="button" disabled={list.loadingMore} onClick={() => void list.loadMore()} className={BUTTON}>
            {list.loadingMore ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : null}
            {t('resume.items.loadMore')}
          </button>
        </div>
      ) : list.items.length > 0 ? (
        <div className="border-t border-border px-4 py-2 text-center text-xs text-ink-3">{t('resume.items.noMore')}</div>
      ) : null}
    </div>
  );
}
