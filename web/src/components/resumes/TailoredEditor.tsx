// 定制简历编辑器（PRD F-07-04 / F-07-05；AC-07-5 / AC-07-6）：左栏内容块列表（增删 / 排序 / 选类型 / 改文本 / 绑定已确认档案项），
// 右栏与服务端渲染规则一致的 Markdown 预览（resumes/tailored.ts renderMarkdown）。
// 受控组件：草稿由 TailoredPanel 持有。每块的问题来自客户端预检（blockProblems）；服务端拒绝保存时再按 details.block_id 高亮。
// 修改建议来源块的文本会自动转成档案绑定块（editText），改回原文则恢复建议来源。

import { useMemo, useState } from 'react';
import type { MouseEvent } from 'react';
import { useTranslation } from 'react-i18next';
import { ArrowDown, ArrowUp, LoaderCircle, Plus, X } from 'lucide-react';
import { profileRefFromHref } from '../../agent/profileRefs';
import { useProfile } from '../../hooks/useProfile';
import { BUTTON, HINT, INPUT, PRIMARY, SELECT } from '../../profile/styles';
import { BINDINGS_MAX, BLOCK_KINDS, BLOCK_TEXT_MAX_CHARS, blockProblems, editText, newBlock, renderMarkdown, type BlockDraft, type BlockIssue } from '../../resumes/tailored';
import type { BlockView } from '../../types';
import { MarkdownView } from '../MarkdownView';
import { Modal } from '../Modal';
import { EvidenceBadge } from './EvidenceBadge';

interface TailoredEditorProps {
  projectId: number;
  blocks: BlockDraft[];
  /** 上一版：判断块是否改动、取建议来源块的原文。 */
  prev: BlockView[];
  /** 客户端预检的问题（blockProblems）。 */
  problems: ReturnType<typeof blockProblems>;
  /** 服务端拒绝保存时指向的块（details.block_id）。 */
  flaggedId: string | null;
  disabled: boolean;
  updatedSeq: number | null;
  dataRevision: number;
  onChange: (blocks: BlockDraft[]) => void;
  /** 点击依据徽标 `[P-n]`（或预览里的引用）：切到档案页定位。 */
  onProfileRef: (id: number) => void;
}

export function TailoredEditor({ projectId, blocks, prev, problems, flaggedId, disabled, updatedSeq, dataRevision, onChange, onProfileRef }: TailoredEditorProps) {
  const { t } = useTranslation();
  const [bindingId, setBindingId] = useState<string | null>(null);
  /** 每块的第一个问题。 */
  const issueById = useMemo(() => {
    const map = new Map<string, BlockIssue>();
    for (const problem of problems) {
      if (problem.blockId !== null && !map.has(problem.blockId)) map.set(problem.blockId, problem.issue);
    }
    return map;
  }, [problems]);
  const preview = useMemo(() => renderMarkdown(blocks), [blocks]);
  const binding = blocks.find((block) => block.block_id === bindingId) ?? null;

  const update = (blockId: string, patch: Partial<BlockDraft>) => onChange(blocks.map((block) => (block.block_id === blockId ? { ...block, ...patch } : block)));
  const remove = (blockId: string) => onChange(blocks.filter((block) => block.block_id !== blockId));
  const move = (index: number, delta: -1 | 1) => {
    const target = index + delta;
    if (target < 0 || target >= blocks.length) return;
    const next = [...blocks];
    [next[index], next[target]] = [next[target], next[index]];
    onChange(next);
  };
  const add = () => onChange([...blocks, newBlock(blocks)]);

  /** 预览里的 `[P-n]` 链接（用户在正文里写的引用）：与消息列表一样委托处理。 */
  const onPreviewClick = (event: MouseEvent<HTMLDivElement>) => {
    const anchor = (event.target as Element).closest('a');
    if (!anchor) return;
    const id = profileRefFromHref(anchor.getAttribute('href') ?? '');
    if (id !== null) onProfileRef(id);
  };

  return (
    <div className="flex min-h-0 flex-1">
      <div className="flex w-[55%] shrink-0 flex-col border-r border-border">
        <ul className="min-h-0 flex-1 space-y-2 overflow-y-auto px-4 py-3">
          {blocks.map((block, index) => {
            const issue = issueById.get(block.block_id.trim());
            const flagged = flaggedId !== null && block.block_id.trim() === flaggedId;
            // 建议来源块改过文本 → 已转为档案绑定块，提醒用户绑定
            const converted = block.suggestion_item_id === null && prev.some((old) => old.block_id === block.block_id && old.suggestion_item_id !== null);
            const chars = [...block.text.trim()].length;
            const rows = Math.min(12, Math.max(2, block.text.split('\n').length + 1));
            return (
              <li key={block.block_id} className={`rounded-lg border bg-panel p-2.5 ${flagged ? 'border-bad' : issue ? 'border-warn/60' : 'border-border'}`}>
                <div className="flex items-center gap-1.5">
                  <span className="truncate font-mono text-xs text-ink-3" title={block.block_id}>
                    {index + 1}. {block.block_id}
                  </span>
                  <select
                    value={block.kind}
                    disabled={disabled}
                    onChange={(event) => update(block.block_id, { kind: event.target.value })}
                    className={`${SELECT} ml-auto`}
                    aria-label={t('resume.tailored.kindLabel')}
                  >
                    {BLOCK_KINDS.map((kind) => (
                      <option key={kind} value={kind}>
                        {t(`resume.tailored.kind.${kind}`)}
                      </option>
                    ))}
                  </select>
                  <button type="button" disabled={disabled || index === 0} onClick={() => move(index, -1)} className={BUTTON} title={t('resume.tailored.moveUp')}>
                    <ArrowUp className="h-3.5 w-3.5" />
                  </button>
                  <button
                    type="button"
                    disabled={disabled || index === blocks.length - 1}
                    onClick={() => move(index, 1)}
                    className={BUTTON}
                    title={t('resume.tailored.moveDown')}
                  >
                    <ArrowDown className="h-3.5 w-3.5" />
                  </button>
                  <button type="button" disabled={disabled} onClick={() => remove(block.block_id)} className={BUTTON} title={t('resume.tailored.remove')}>
                    <X className="h-3.5 w-3.5" />
                  </button>
                </div>
                <textarea
                  value={block.text}
                  disabled={disabled}
                  rows={rows}
                  onChange={(event) => onChange(editText(blocks, prev, block.block_id, event.target.value))}
                  className={`${INPUT} mt-1.5 font-mono text-xs leading-5`}
                  aria-label={t('resume.tailored.textLabel')}
                />
                <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
                  <EvidenceBadge kind={block.kind} profileItemIds={block.profile_item_ids} suggestionItemId={block.suggestion_item_id} onProfileRef={onProfileRef} />
                  <button type="button" disabled={disabled} onClick={() => setBindingId(block.block_id)} className={`${BUTTON} ml-auto`}>
                    {t('resume.tailored.bind')}
                  </button>
                </div>
                {block.suggestion_item_id !== null ? (
                  <div className={`${HINT}`}>{t('resume.tailored.sourceHint', { ref: `S${block.suggestion_item_id}` })}</div>
                ) : null}
                {converted ? <div className={`${HINT} text-warn`}>{t('resume.tailored.converted')}</div> : null}
                {flagged ? <div className={`${HINT} text-bad`}>{t('resume.tailored.flagged')}</div> : null}
                {issue ? <div className={`${HINT} text-bad`}>{t(`resume.tailored.issue.${issue}`)}</div> : null}
                {chars > BLOCK_TEXT_MAX_CHARS * 0.9 ? <div className={`${HINT} ${chars > BLOCK_TEXT_MAX_CHARS ? 'text-bad' : ''}`}>{t('resume.tailored.textCount', { n: chars, max: BLOCK_TEXT_MAX_CHARS })}</div> : null}
              </li>
            );
          })}
        </ul>
        <div className="shrink-0 border-t border-border px-4 py-2">
          <button type="button" disabled={disabled} onClick={add} className={BUTTON}>
            <Plus className="h-3.5 w-3.5" />
            {t('resume.tailored.add')}
          </button>
        </div>
      </div>

      <div className="min-w-0 flex-1 overflow-y-auto px-4 py-3" onClick={onPreviewClick}>
        <div className="mb-2 flex items-center justify-between">
          <h4 className="text-xs font-medium text-ink-2">{t('resume.tailored.previewTitle')}</h4>
          <span className="text-xs text-ink-3">{t('resume.tailored.previewHint')}</span>
        </div>
        {blocks.length === 0 ? <div className="text-sm text-ink-3">{t('resume.tailored.previewEmpty')}</div> : <MarkdownView text={preview} />}
      </div>

      {binding ? (
        <BindModal
          projectId={projectId}
          block={binding}
          updatedSeq={updatedSeq}
          dataRevision={dataRevision}
          onClose={() => setBindingId(null)}
          onSubmit={(ids) => {
            update(binding.block_id, { profile_item_ids: ids });
            setBindingId(null);
          }}
        />
      ) : null}
    </div>
  );
}

interface BindModalProps {
  projectId: number;
  block: BlockDraft;
  updatedSeq: number | null;
  dataRevision: number;
  onClose: () => void;
  onSubmit: (profileItemIds: number[]) => void;
}

/** 绑定档案项：从已确认档案项里勾选（事实型块至少 1 个、最多 20 个，由保存前预检把关）。 */
function BindModal({ projectId, block, updatedSeq, dataRevision, onClose, onSubmit }: BindModalProps) {
  const { t } = useTranslation();
  const list = useProfile(projectId, { status: 'confirmed', kind: '' }, updatedSeq, dataRevision);
  const [selected, setSelected] = useState<number[]>(block.profile_item_ids);
  const tooMany = selected.length > BINDINGS_MAX;
  const toggle = (id: number) => setSelected((prev) => (prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id]));
  return (
    <Modal
      title={t('resume.tailored.bindTitle', { id: block.block_id })}
      onClose={onClose}
      wide
      footer={
        <div className="flex items-center justify-end gap-2">
          <button type="button" onClick={onClose} className={BUTTON}>
            {t('common.cancel')}
          </button>
          <button type="button" disabled={tooMany} onClick={() => onSubmit(selected)} className={PRIMARY}>
            {t('resume.tailored.bindAction', { n: selected.length })}
          </button>
        </div>
      }
    >
      <div className="space-y-2">
        <div className="text-xs text-ink-2">{t('resume.tailored.bindHint')}</div>
        {tooMany ? <div className="text-xs text-bad">{t('resume.tailored.issue.bindings_too_many')}</div> : null}
        {list.error ? <div className="text-xs text-bad">{t('resume.items.loadFailed', { message: list.error })}</div> : null}
        {list.items.length === 0 ? <div className="text-xs text-ink-3">{list.loading ? t('common.loading') : t('resume.review.rebindEmpty')}</div> : null}
        <ul className="max-h-80 space-y-1 overflow-y-auto">
          {list.items.map((profileItem) => (
            <li key={profileItem.id}>
              <label className="flex cursor-pointer items-start gap-2 rounded-md border border-border bg-canvas px-2 py-1.5 text-sm hover:bg-hover">
                <input type="checkbox" checked={selected.includes(profileItem.id)} onChange={() => toggle(profileItem.id)} className="mt-1 accent-accent" />
                <span className="min-w-0">
                  <span className="font-mono text-xs text-accent">{profileItem.ref}</span> <span className="text-ink">{profileItem.label}</span>
                  <span className="block text-xs text-ink-3">{t(`resume.items.kind.${profileItem.kind}`, { defaultValue: profileItem.kind })}</span>
                </span>
              </label>
            </li>
          ))}
        </ul>
        {list.nextCursor !== null ? (
          <button type="button" disabled={list.loadingMore} onClick={() => void list.loadMore()} className={BUTTON}>
            {list.loadingMore ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : null}
            {t('resume.items.loadMore')}
          </button>
        ) : null}
      </div>
    </Modal>
  );
}
