// 建议审阅（PRD F-07-02 / F-07-03 / F-07-04；AC-07-1 … AC-07-5）：左栏有建议草案的岗位列表，右栏 JD 拆解 + 建议卡片。
// 接受 / 拒绝 / 编辑先记在本地，「保存审阅决定」整单 PUT（409 = 草案已重新生成 → 重读并作废本地改动）；
// 「重新绑定」与「我确认这段经历属实」先把本地改动保存掉，再即时写入（服务端重评风险、重置该条决定），然后重读详情与列表。
// 「继续：让 Agent 生成定制简历」发送 tailor-resume 技能的流程 B（Agent 会先重新读取这里的审阅结果）。

import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { LoaderCircle, RefreshCw, Send } from 'lucide-react';
import { api, errorMessage } from '../../api';
import type { useAgentStream } from '../../hooks/useAgentStream';
import { useProfile } from '../../hooks/useProfile';
import { dispositionAccepted } from '../../profile/autoParse';
import { BUTTON, HINT, INPUT, LABEL, PRIMARY, SECTION } from '../../profile/styles';
import {
  EDITED_TEXT_MAX_CHARS,
  conversationSourceRef,
  decisionInput,
  decisionsToSave,
  editChange,
  errorItemId,
  factPreset,
  isRevisionConflict,
  itemRef,
  savedSuggestionFromRun,
  tailorResumePrompt,
  toolCallIdForSuggestion,
  type LocalChange,
} from '../../resumes/suggestions';
import type { JdRequirements, SuggestionDecision, SuggestionItem, SuggestionSummary, SuggestionView } from '../../types';
import { formatTime } from '../../util';
import { Modal } from '../Modal';
import { ProfileItemModal } from '../profile/ProfileItemModal';
import { SuggestionCard } from './SuggestionCard';

const JD_BUCKETS = ['required', 'preferred', 'nice_to_have'] as const;

function summaryOf(view: SuggestionView): SuggestionSummary {
  return { id: view.id, project_id: view.project_id, job_id: view.job_id, job: view.job, revision: view.revision, status: view.status, counts: view.counts, updated_at: view.updated_at };
}

interface ReviewPanelProps {
  projectId: number;
  stream: ReturnType<typeof useAgentStream>;
  onNotice: (message: string) => void;
  /** 深链：选中该岗位的草案（工具卡片「去审阅」/ 保存草案成功后自动跳转）；处理完经 onReviewHandled 清掉。 */
  reviewJobId: number | null;
  onReviewHandled: () => void;
  /** 点击绑定芯片 `[P-n]`：切到档案页定位。 */
  onProfileRef: (id: number) => void;
}

export function ReviewPanel({ projectId, stream, onNotice, reviewJobId, onReviewHandled, onProfileRef }: ReviewPanelProps) {
  const { t } = useTranslation();
  const [summaries, setSummaries] = useState<SuggestionSummary[]>([]);
  const [listLoading, setListLoading] = useState(false);
  const [listError, setListError] = useState<string | null>(null);
  const [listNonce, setListNonce] = useState(0);
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [view, setView] = useState<SuggestionView | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [detailNonce, setDetailNonce] = useState(0);
  const [changes, setChanges] = useState<Record<number, LocalChange>>({});
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<{ message: string; itemId: number | null } | null>(null);
  const [editingId, setEditingId] = useState<number | null>(null);
  const [rebindingId, setRebindingId] = useState<number | null>(null);
  const [factId, setFactId] = useState<number | null>(null);
  const [sending, setSending] = useState(false);

  const bumpList = useCallback(() => setListNonce((n) => n + 1), []);
  const reloadDetail = useCallback(() => setDetailNonce((n) => n + 1), []);
  const resetLocal = useCallback(() => {
    setChanges({});
    setSaveError(null);
    setEditingId(null);
    setRebindingId(null);
    setFactId(null);
  }, []);

  // 换方向：选中 / 详情 / 本地改动都只对旧方向有意义
  useEffect(() => {
    setSelectedId(null);
    setView(null);
    resetLocal();
  }, [projectId, resetLocal]);

  useEffect(() => {
    let cancelled = false;
    setListLoading(true);
    api.suggestions
      .list(projectId)
      .then((items) => {
        if (cancelled) return;
        setSummaries(items);
        setListError(null);
        setListLoading(false);
      })
      .catch((e: unknown) => {
        if (cancelled) return;
        setListError(errorMessage(e));
        setListLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [projectId, listNonce]);

  // Agent 在对话里保存了草案（实时看到的工具运行结束）→ 列表与详情重读
  const savedCount = Object.values(stream.toolRuns).filter((run) => savedSuggestionFromRun(run) !== null).length;
  const savedCountRef = useRef(savedCount);
  useEffect(() => {
    if (savedCount === savedCountRef.current) return;
    savedCountRef.current = savedCount;
    bumpList();
    reloadDetail();
  }, [savedCount, bumpList, reloadDetail]);

  // 深链：列表里找到就选中；没有（列表可能还没刷新）就按岗位读一次
  useEffect(() => {
    if (reviewJobId === null || listLoading) return undefined;
    const known = summaries.find((s) => s.job_id === reviewJobId) ?? null;
    if (known) {
      if (known.id !== selectedId) {
        setSelectedId(known.id);
        resetLocal();
      }
      onReviewHandled();
      return undefined;
    }
    let cancelled = false;
    api.suggestions
      .byJob(reviewJobId, projectId)
      .then((draft) => {
        if (cancelled) return;
        if (draft) {
          setSummaries((prev) => (prev.some((s) => s.id === draft.id) ? prev : [summaryOf(draft), ...prev]));
          if (draft.id !== selectedId) {
            setSelectedId(draft.id);
            resetLocal();
          }
        } else {
          onNotice(t('resume.review.noDraft'));
        }
        onReviewHandled();
      })
      .catch((e: unknown) => {
        if (cancelled) return;
        onNotice(t('resume.review.loadFailed', { message: errorMessage(e) }));
        onReviewHandled();
      });
    return () => {
      cancelled = true;
    };
  }, [reviewJobId, summaries, listLoading, projectId, selectedId, resetLocal, onNotice, onReviewHandled, t]);

  // 没有选中时默认看最近的一份
  useEffect(() => {
    if (selectedId === null && summaries.length > 0) setSelectedId(summaries[0].id);
  }, [selectedId, summaries]);

  const dirtyCount = Object.keys(changes).length;
  // 详情 effect 的闭包里要读到最新的视图 / 未保存数（不作为依赖，避免多余的重读）
  const viewRef = useRef<SuggestionView | null>(null);
  const dirtyRef = useRef(dirtyCount);
  viewRef.current = view;
  dirtyRef.current = dirtyCount;

  useEffect(() => {
    if (selectedId === null) {
      setView(null);
      return undefined;
    }
    let cancelled = false;
    setDetailLoading(true);
    api.suggestions
      .get(selectedId, projectId)
      .then((draft) => {
        if (cancelled) return;
        const previous = viewRef.current;
        if (previous && previous.id === draft.id && previous.revision !== draft.revision) {
          // 同一份草案被重新生成：条目编号已换，本地改动作废
          setChanges({});
          setSaveError(null);
          if (dirtyRef.current > 0) onNotice(t('resume.review.revisionChanged'));
        }
        setView(draft);
        setDetailError(null);
        setDetailLoading(false);
      })
      .catch((e: unknown) => {
        if (cancelled) return;
        setDetailError(errorMessage(e));
        setDetailLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [selectedId, projectId, detailNonce, onNotice, t]);

  const select = (id: number) => {
    if (id === selectedId) return;
    setSelectedId(id);
    resetLocal();
  };

  const byId = (id: number | null): SuggestionItem | null => view?.items.find((item) => item.suggestion_item_id === id) ?? null;
  const editingItem = byId(editingId);
  const rebindingItem = byId(rebindingId);
  const factItem = byId(factId);

  const onDecision = (item: SuggestionItem, decision: SuggestionDecision) =>
    setChanges((prev) => {
      const next = { ...prev[item.suggestion_item_id], decision };
      const rest = { ...prev };
      // 与服务端状态一致 → 不必提交
      if (decisionInput(item, next) === null) delete rest[item.suggestion_item_id];
      else rest[item.suggestion_item_id] = next;
      return rest;
    });

  const handleRevisionConflict = useCallback(() => {
    resetLocal();
    bumpList();
    reloadDetail();
    onNotice(t('resume.review.revisionChanged'));
  }, [resetLocal, bumpList, reloadDetail, onNotice, t]);

  /** 整单保存；成功返回最新视图。409 → 重读列表 / 详情并作废本地改动。 */
  const persistChanges = useCallback(async (): Promise<SuggestionView | null> => {
    if (!view) return null;
    const inputs = decisionsToSave(view, changes);
    if (!inputs) return view;
    setSaving(true);
    try {
      const next = await api.suggestions.putDecisions(view.id, { revision: view.revision, decisions: inputs }, projectId);
      setView(next);
      setChanges({});
      setSaveError(null);
      bumpList();
      return next;
    } catch (e) {
      if (isRevisionConflict(e)) {
        handleRevisionConflict();
      } else {
        setSaveError({ message: errorMessage(e), itemId: errorItemId(e) });
      }
      return null;
    } finally {
      setSaving(false);
    }
  }, [view, changes, projectId, bumpList, handleRevisionConflict]);

  const save = async () => {
    if (dirtyCount === 0 || saving) return;
    if (await persistChanges()) onNotice(t('resume.review.saved'));
  };

  /** 「重新绑定」：先把本地改动保存掉（否则编辑会被新的评估哈希孤立），再打开勾选框。 */
  const openRebind = async (item: SuggestionItem) => {
    if (await persistChanges()) setRebindingId(item.suggestion_item_id);
  };

  const rebind = async (item: SuggestionItem, profileItemIds: number[]) => {
    setRebindingId(null);
    const latest = await persistChanges();
    if (!latest) return;
    try {
      setView(await api.suggestions.rebind(latest.id, item.suggestion_item_id, { revision: latest.revision, profile_item_ids: profileItemIds }, projectId));
      setChanges((prev) => {
        const rest = { ...prev };
        delete rest[item.suggestion_item_id];
        return rest;
      });
      bumpList();
    } catch (e) {
      if (isRevisionConflict(e)) handleRevisionConflict();
      else onNotice(t('resume.review.rebindFailed', { ref: itemRef(item), message: errorMessage(e) }));
    }
  };

  /** 「我确认这段经历属实」：先保存本地改动，再以保存这份建议的对话为来源建档。 */
  const openConfirmFact = async (item: SuggestionItem) => {
    const latest = await persistChanges();
    if (!latest) return;
    setFactId(item.suggestion_item_id);
  };
  const sourceToolCallId = view ? toolCallIdForSuggestion(stream.toolRuns, view.id) : null;
  const sessionId = stream.snapshot?.session?.id ?? null;
  const factSourceRef = factItem && sourceToolCallId && view ? conversationSourceRef(sessionId, sourceToolCallId, { suggestion_id: view.id, item_id: factItem.suggestion_item_id }) : null;
  const canConfirmFact = sourceToolCallId !== null && sessionId !== null;

  const onFactSaved = async (_message: string, created?: { id: number }) => {
    const item = factItem;
    setFactId(null);
    if (!item || !created || !view) return;
    try {
      await api.profile.confirm([created.id], projectId);
      setView(await api.suggestions.rebind(view.id, item.suggestion_item_id, { revision: view.revision, profile_item_ids: [...item.profile_item_ids, created.id] }, projectId));
      setChanges((prev) => {
        const rest = { ...prev };
        delete rest[item.suggestion_item_id];
        return rest;
      });
      bumpList();
      onNotice(t('resume.review.confirmFact.done', { ref: itemRef(item) }));
    } catch (e) {
      if (isRevisionConflict(e)) handleRevisionConflict();
      else onNotice(t('resume.review.rebindFailed', { ref: itemRef(item), message: errorMessage(e) }));
    }
  };

  const agentStatus = stream.snapshot?.status ?? 'idle';
  const canSend = agentStatus === 'ready' && stream.connection === 'open';
  const sendGenerate = async () => {
    if (!view || !canSend || sending) return;
    setSending(true);
    try {
      const { disposition } = await api.agent.prompt(tailorResumePrompt(view.job_id));
      onNotice(
        dispositionAccepted(disposition)
          ? t('resume.review.generateSent', { job: `${view.job.title} · ${view.job.company}` })
          : t('resume.review.generateUnaccepted', { disposition }),
      );
    } catch (e) {
      onNotice(t('resume.parse.failed', { message: errorMessage(e) }));
    } finally {
      setSending(false);
    }
  };

  return (
    <div className="flex min-h-0 flex-1">
      <aside className="flex w-72 shrink-0 flex-col border-r border-border">
        <div className="flex items-center justify-between border-b border-border px-4 py-2">
          <h3 className={SECTION}>{t('resume.review.listTitle')}</h3>
          <button type="button" disabled={listLoading} onClick={bumpList} className="p-1 text-ink-3 hover:text-ink" title={t('jobs.filter.refresh')}>
            <RefreshCw className={`h-3.5 w-3.5 ${listLoading ? 'animate-spin' : ''}`} />
          </button>
        </div>
        {listError ? <div className="mx-3 mt-2 text-xs text-bad">{t('resume.review.loadFailed', { message: listError })}</div> : null}
        {!listError && summaries.length === 0 ? (
          <div className="px-4 py-6 text-sm text-ink-3">{listLoading ? t('common.loading') : t('resume.review.empty')}</div>
        ) : null}
        <ul className="min-h-0 flex-1 space-y-1.5 overflow-y-auto px-2 py-2">
          {summaries.map((summary) => (
            <li key={summary.id}>
              <button
                type="button"
                onClick={() => select(summary.id)}
                className={`w-full rounded-lg border px-3 py-2 text-left hover:bg-hover ${summary.id === selectedId ? 'border-accent bg-accent-soft/30' : 'border-border'}`}
              >
                <div className="truncate text-sm text-ink">
                  {summary.job.title} · {summary.job.company}
                </div>
                <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-xs text-ink-3">
                  <span className={`rounded-full px-1.5 py-0 ${summary.status === 'reviewed' ? 'bg-ok-soft text-ok' : 'bg-canvas'}`}>{t(`resume.review.status.${summary.status}`, { defaultValue: summary.status })}</span>
                  <span>{t('resume.review.progress', { approved: summary.counts.approved, total: summary.counts.total })}</span>
                  <span>{t('resume.review.revision', { n: summary.revision })}</span>
                  <span className="ml-auto">{formatTime(summary.updated_at)}</span>
                </div>
              </button>
            </li>
          ))}
        </ul>
      </aside>

      <section className="flex min-w-0 flex-1 flex-col">
        {view === null ? (
          <div className="flex flex-1 items-center justify-center text-sm text-ink-3">
            {detailLoading ? t('common.loading') : detailError ? t('resume.review.loadFailed', { message: detailError }) : t('resume.review.emptyDetail')}
          </div>
        ) : (
          <>
            <header className="shrink-0 border-b border-border px-4 py-3">
              <div className="flex items-start gap-3">
                <div className="min-w-0 flex-1">
                  <h3 className="truncate text-base font-semibold text-ink">{view.job.title}</h3>
                  <div className="text-xs text-ink-3">{[view.job.company, view.job.city, view.job.salary_text].filter(Boolean).join(' · ')}</div>
                </div>
                <div className="shrink-0 text-right text-xs text-ink-3">
                  <div>
                    <span className={`rounded-full px-1.5 py-0 ${view.status === 'reviewed' ? 'bg-ok-soft text-ok' : 'bg-canvas'}`}>{t(`resume.review.status.${view.status}`, { defaultValue: view.status })}</span>
                    {' · '}
                    {t('resume.review.revision', { n: view.revision })}
                  </div>
                  <div className="mt-1">{t('resume.review.progress', { approved: view.counts.approved, total: view.counts.total })}</div>
                </div>
              </div>
              <details open className="mt-3 rounded-lg border border-border bg-canvas px-3 py-2">
                <summary className="cursor-pointer select-none text-xs text-ink-2">
                  {t('resume.review.jd.title')}
                  <span className="ml-2 text-ink-3">{t('resume.review.jd.summary', { required: view.jd_requirements.required.length, preferred: view.jd_requirements.preferred.length, nice: view.jd_requirements.nice_to_have.length })}</span>
                </summary>
                <JdRequirementsView requirements={view.jd_requirements} />
              </details>
            </header>

            <ul className="min-h-0 flex-1 space-y-2 overflow-y-auto px-4 py-3">
              {detailLoading ? <LoaderCircle className="h-4 w-4 animate-spin text-ink-3" aria-label={t('common.loading')} /> : null}
              {view.items.map((item) => (
                <SuggestionCard
                  key={item.suggestion_item_id}
                  item={item}
                  change={changes[item.suggestion_item_id]}
                  flagged={saveError?.itemId === item.suggestion_item_id}
                  busy={saving}
                  onDecision={onDecision}
                  onEdit={(target) => setEditingId(target.suggestion_item_id)}
                  onRebind={(target) => void openRebind(target)}
                  onConfirmFact={(target) => void openConfirmFact(target)}
                  canConfirmFact={canConfirmFact}
                  onProfileRef={onProfileRef}
                />
              ))}
            </ul>

            <footer className="shrink-0 border-t border-border px-4 py-2">
              {saveError ? <div className="mb-2 text-xs text-bad">{t('resume.review.saveFailed', { message: saveError.message })}</div> : null}
              <div className="flex flex-wrap items-center gap-2">
                <span className="text-xs text-ink-3">{dirtyCount > 0 ? t('resume.review.dirty', { n: dirtyCount }) : t('resume.review.clean')}</span>
                <button type="button" disabled={dirtyCount === 0 || saving} onClick={() => void save()} className={`${PRIMARY} ml-auto`}>
                  {saving ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : null}
                  {t('resume.review.save')}
                </button>
                <button
                  type="button"
                  disabled={dirtyCount > 0 || view.counts.approved === 0 || !canSend || sending}
                  onClick={() => void sendGenerate()}
                  title={dirtyCount > 0 ? t('resume.review.generateUnsaved') : view.counts.approved === 0 ? t('resume.review.generateNoApproved') : canSend ? undefined : t('chat.placeholderNotReady')}
                  className={BUTTON}
                >
                  {sending ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <Send className="h-3.5 w-3.5" />}
                  {t('resume.review.continue')}
                </button>
              </div>
            </footer>
          </>
        )}
      </section>

      {editingItem ? (
        <EditModal
          item={editingItem}
          change={changes[editingItem.suggestion_item_id]}
          onClose={() => setEditingId(null)}
          onSave={(text) => {
            setChanges((prev) => {
              const next = editChange(editingItem, prev[editingItem.suggestion_item_id], text);
              const rest = { ...prev };
              if (next === undefined) delete rest[editingItem.suggestion_item_id];
              else rest[editingItem.suggestion_item_id] = next;
              return rest;
            });
            setEditingId(null);
          }}
        />
      ) : null}

      {rebindingItem ? (
        <RebindModal
          projectId={projectId}
          item={rebindingItem}
          updatedSeq={stream.profileUpdated?.seq ?? null}
          dataRevision={stream.dataRevision}
          onClose={() => setRebindingId(null)}
          onSubmit={(ids) => void rebind(rebindingItem, ids)}
        />
      ) : null}

      {factItem && factSourceRef ? (
        <ProfileItemModal
          editor={{ mode: 'create', preset: factPreset(factItem, factSourceRef) }}
          projectId={projectId}
          onClose={() => setFactId(null)}
          onSaved={(message, created) => void onFactSaved(message, created)}
        />
      ) : null}
    </div>
  );
}

function JdRequirementsView({ requirements }: { requirements: JdRequirements }) {
  const { t } = useTranslation();
  return (
    <div className="mt-2 grid grid-cols-3 gap-3">
      {JD_BUCKETS.map((bucket) => (
        <div key={bucket}>
          <div className="text-xs font-medium text-ink-2">
            {t(`resume.review.jd.${bucket}`)} ({requirements[bucket].length})
          </div>
          <ul className="mt-1 space-y-1">
            {requirements[bucket].map((requirement, index) => (
              <li key={index} className="text-xs text-ink-2">
                {requirement.text}
                {requirement.quote ? <span className="block text-ink-3">「{requirement.quote}」</span> : null}
              </li>
            ))}
          </ul>
        </div>
      ))}
    </div>
  );
}

interface EditModalProps {
  item: SuggestionItem;
  change: LocalChange | undefined;
  onClose: () => void;
  onSave: (text: string) => void;
}

/** 编辑建议文本：保存后该条回到待定，需重新绑定（或确认属实）后才能接受；文本回到服务端生效值 = 撤回编辑。 */
function EditModal({ item, change, onClose, onSave }: EditModalProps) {
  const { t } = useTranslation();
  const [draft, setDraft] = useState(change?.edited_text ?? item.effective_text);
  const trimmed = draft.trim();
  const tooLong = [...trimmed].length > EDITED_TEXT_MAX_CHARS;
  return (
    <Modal
      title={t('resume.review.editTitle', { ref: itemRef(item) })}
      onClose={onClose}
      wide
      footer={
        <div className="flex items-center justify-end gap-2">
          <button type="button" onClick={onClose} className={BUTTON}>
            {t('common.cancel')}
          </button>
          <button type="button" disabled={!trimmed || tooLong} onClick={() => onSave(trimmed)} className={PRIMARY}>
            {t('common.save')}
          </button>
        </div>
      }
    >
      <div className="space-y-3">
        <div className="text-xs text-ink-2">{t('resume.review.editHint')}</div>
        {item.original ? (
          <div>
            <div className="text-xs text-ink-3">{t('resume.review.original')}</div>
            <div className="whitespace-pre-wrap rounded-md bg-canvas p-2 text-sm text-ink-2">{item.original}</div>
          </div>
        ) : null}
        <label className="block">
          <span className={LABEL}>{t('resume.review.editText')}</span>
          <textarea value={draft} onChange={(event) => setDraft(event.target.value)} rows={8} className={`${INPUT} font-mono text-xs leading-5`} />
          <span className={`${HINT} ${tooLong ? 'text-bad' : ''}`}>{t('resume.review.editCount', { n: [...trimmed].length, max: EDITED_TEXT_MAX_CHARS })}</span>
        </label>
      </div>
    </Modal>
  );
}

interface RebindModalProps {
  projectId: number;
  item: SuggestionItem;
  updatedSeq: number | null;
  dataRevision: number;
  onClose: () => void;
  onSubmit: (profileItemIds: number[]) => void;
}

/** 重新绑定：从已确认档案项里勾选（至少 1 个）；服务端把风险重评为 safe、决定重置为待定（保留编辑文本）。 */
function RebindModal({ projectId, item, updatedSeq, dataRevision, onClose, onSubmit }: RebindModalProps) {
  const { t } = useTranslation();
  const list = useProfile(projectId, { status: 'confirmed', kind: '' }, updatedSeq, dataRevision);
  const [selected, setSelected] = useState<number[]>(item.profile_item_ids);
  const [busy, setBusy] = useState(false);
  const toggle = (id: number) => setSelected((prev) => (prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id]));
  const submit = () => {
    if (selected.length === 0 || busy) return;
    setBusy(true);
    onSubmit(selected);
  };
  return (
    <Modal
      title={t('resume.review.rebindTitle', { ref: itemRef(item) })}
      onClose={onClose}
      wide
      footer={
        <div className="flex items-center justify-end gap-2">
          <button type="button" disabled={busy} onClick={onClose} className={BUTTON}>
            {t('common.cancel')}
          </button>
          <button type="button" disabled={busy || selected.length === 0} onClick={submit} className={PRIMARY}>
            {busy ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : null}
            {t('resume.review.rebindAction', { n: selected.length })}
          </button>
        </div>
      }
    >
      <div className="space-y-2">
        <div className="text-xs text-ink-2">{t('resume.review.rebindHint', { ref: itemRef(item) })}</div>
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
