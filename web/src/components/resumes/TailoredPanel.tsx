// 定制简历（PRD F-07-04 / F-07-05；AC-07-5 … AC-07-7）：左栏列表，右栏编辑器（TailoredEditor）+「保存」。
// 保存 = PUT 全部内容块：先过客户端预检（格式 + 改动的事实型块没有绑定），再由服务端校验证据
// （与上一版完全相同的块不再校验——AC-07-6）；409 = 别处已保存 → 重读并作废本地改动；422 按 details.block_id 高亮。
// 「打开文件位置」走桌面桥接（相对 HOME 的目录），非桌面环境不显示；「回到岗位」「查看建议」深链到岗位抽屉 / 建议审阅。
// Agent 在对话里重新生成当前简历（save_tailored_resume 成功且 revision 改变）→ 重读详情，本地改动作废；
// 其他简历保存或同版本重读只更新列表与服务端视图，不覆盖未保存草稿。

import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Briefcase, FolderOpen, LoaderCircle, MessageSquare, RefreshCw, Save } from 'lucide-react';
import { ApiError, api, errorMessage } from '../../api';
import type { useAgentStream } from '../../hooks/useAgentStream';
import { BUTTON, PRIMARY, SECTION } from '../../profile/styles';
import { isRevisionConflict } from '../../resumes/suggestions';
import {
  blockInput,
  blockProblems,
  draftFromView,
  draftsEqual,
  errorBlockId,
  folderOf,
  saveErrorKey,
  reconcileDrafts,
  savedTailoredFromRun,
  type BlockDraft,
} from '../../resumes/tailored';
import type { TailoredSummary, TailoredView } from '../../types';
import { formatTime } from '../../util';
import { TailoredEditor } from './TailoredEditor';

function summaryOf(view: TailoredView): TailoredSummary {
  return {
    id: view.id,
    project_id: view.project_id,
    job_id: view.job_id,
    job: view.job,
    suggestion_id: view.suggestion_id,
    revision: view.revision,
    block_count: view.block_count,
    file_name: view.file_name,
    updated_at: view.updated_at,
  };
}

interface TailoredPanelProps {
  projectId: number;
  stream: ReturnType<typeof useAgentStream>;
  onNotice: (message: string) => void;
  /** 深链：选中该定制简历（抽屉「定制简历」小节 / 工具卡片「打开」/ Agent 保存成功后自动跳转）；处理完经 onTailoredHandled 清掉。 */
  tailoredResumeId: number | null;
  onTailoredHandled: () => void;
  /** 点击依据徽标 `[P-n]`：切到档案页定位。 */
  onProfileRef: (id: number) => void;
  /** 「回到岗位」：切到岗位页并打开该岗位的抽屉。 */
  onBackToJob: (jobId: number) => void;
  /** 「查看建议」：切到「建议审阅」并选中该岗位。 */
  onOpenReview: (jobId: number) => void;
}

export function TailoredPanel({ projectId, stream, onNotice, tailoredResumeId, onTailoredHandled, onProfileRef, onBackToJob, onOpenReview }: TailoredPanelProps) {
  const { t } = useTranslation();
  const [summaries, setSummaries] = useState<TailoredSummary[]>([]);
  const [listLoading, setListLoading] = useState(false);
  const [listError, setListError] = useState<string | null>(null);
  const [listNonce, setListNonce] = useState(0);
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [view, setView] = useState<TailoredView | null>(null);
  const [drafts, setDrafts] = useState<BlockDraft[] | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [detailNonce, setDetailNonce] = useState(0);
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<{ message: string; blockId: string | null } | null>(null);

  const bumpList = useCallback(() => setListNonce((n) => n + 1), []);
  const reloadDetail = useCallback(() => setDetailNonce((n) => n + 1), []);

  // 换方向：选中 / 详情 / 草稿都只对旧方向有意义
  useEffect(() => {
    setSelectedId(null);
    setView(null);
    setDrafts(null);
    setSaveError(null);
  }, [projectId]);

  useEffect(() => {
    let cancelled = false;
    setListLoading(true);
    api.tailored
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

  // Agent 在对话里保存了定制简历（实时看到的工具运行结束）→ 列表与详情重读
  const savedCount = Object.values(stream.toolRuns).filter((run) => savedTailoredFromRun(run) !== null).length;
  const savedCountRef = useRef(savedCount);
  useEffect(() => {
    if (savedCount === savedCountRef.current) return;
    savedCountRef.current = savedCount;
    bumpList();
    reloadDetail();
  }, [savedCount, bumpList, reloadDetail]);

  // 深链：列表里找到就选中；没有（列表可能还没刷新）就按 id 读一次
  useEffect(() => {
    if (tailoredResumeId === null || listLoading) return undefined;
    const known = summaries.find((s) => s.id === tailoredResumeId) ?? null;
    if (known) {
      setSelectedId(known.id);
      onTailoredHandled();
      return undefined;
    }
    let cancelled = false;
    api.tailored
      .get(tailoredResumeId, projectId)
      .then((latest) => {
        if (cancelled) return;
        setSummaries((prev) => (prev.some((s) => s.id === latest.id) ? prev : [summaryOf(latest), ...prev]));
        setSelectedId(latest.id);
        onTailoredHandled();
      })
      .catch((e: unknown) => {
        if (cancelled) return;
        onNotice(e instanceof ApiError && e.status === 404 ? t('resume.tailored.missing') : t('resume.tailored.loadFailed', { message: errorMessage(e) }));
        onTailoredHandled();
      });
    return () => {
      cancelled = true;
    };
  }, [tailoredResumeId, summaries, listLoading, projectId, onNotice, onTailoredHandled, t]);

  // 没有选中时默认看最近的一份
  useEffect(() => {
    if (selectedId === null && summaries.length > 0) setSelectedId(summaries[0].id);
  }, [selectedId, summaries]);

  const dirty = view !== null && drafts !== null && !draftsEqual(drafts, view.blocks);
  // 详情 effect 的闭包里要读到响应到达时的最新视图 / 草稿（不作为依赖，避免多余的重读）
  const viewRef = useRef<TailoredView | null>(null);
  const draftsRef = useRef<BlockDraft[] | null>(null);
  viewRef.current = view;
  draftsRef.current = drafts;

  useEffect(() => {
    if (selectedId === null) {
      setView(null);
      setDrafts(null);
      return undefined;
    }
    let cancelled = false;
    setDetailLoading(true);
    api.tailored
      .get(selectedId, projectId)
      .then((latest) => {
        if (cancelled) return;
        const previous = viewRef.current;
        const reconciled = reconcileDrafts(previous, draftsRef.current, latest);
        if (reconciled.revisionChanged) {
          // 同一份简历被别处保存 / 重新生成：本地改动作废
          onNotice(t('resume.tailored.revisionChanged'));
        }
        setView(latest);
        setDrafts(reconciled.drafts);
        setSaveError(null);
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
    setSaveError(null);
  };

  const problems = view !== null && drafts !== null ? blockProblems(drafts, view.blocks) : [];
  const firstProblem = problems[0] ?? null;

  const save = async () => {
    if (!view || !drafts || saving) return;
    if (firstProblem) return;
    setSaving(true);
    try {
      const latest = await api.tailored.update(view.id, { revision: view.revision, content_blocks: drafts.map(blockInput) }, projectId);
      setView(latest);
      setDrafts(latest.blocks.map(draftFromView));
      setSaveError(null);
      bumpList();
      onNotice(t('resume.tailored.saved', { revision: latest.revision }));
    } catch (e) {
      if (isRevisionConflict(e)) {
        setSaveError(null);
        bumpList();
        reloadDetail();
        onNotice(t('resume.tailored.error.conflict'));
      } else {
        const key = saveErrorKey(e);
        setSaveError({ message: key ? t(`resume.tailored.error.${key}`) : errorMessage(e), blockId: errorBlockId(e) });
      }
    } finally {
      setSaving(false);
    }
  };

  const folder = view ? folderOf(view.file_path) : null;
  const openFolder = () => {
    if (!folder) return;
    window.bossagentDesktop?.openPath(folder).catch((e: unknown) => onNotice(t('resume.tailored.openFolderFailed', { message: String(e) })));
  };

  return (
    <div className="flex min-h-0 flex-1">
      <aside className="flex w-72 shrink-0 flex-col border-r border-border">
        <div className="flex items-center justify-between border-b border-border px-4 py-2">
          <h3 className={SECTION}>{t('resume.tailored.listTitle')}</h3>
          <button type="button" disabled={listLoading} onClick={bumpList} className="p-1 text-ink-3 hover:text-ink" title={t('jobs.filter.refresh')}>
            <RefreshCw className={`h-3.5 w-3.5 ${listLoading ? 'animate-spin' : ''}`} />
          </button>
        </div>
        {listError ? <div className="mx-3 mt-2 text-xs text-bad">{t('resume.tailored.loadFailed', { message: listError })}</div> : null}
        {!listError && summaries.length === 0 ? (
          <div className="px-4 py-6 text-sm text-ink-3">
            {listLoading ? t('common.loading') : t('resume.tailored.empty')}
            <div className="mt-1 text-xs">{t('resume.tailored.emptyDetail')}</div>
          </div>
        ) : null}
        <ul className="min-h-0 flex-1 space-y-1.5 overflow-y-auto px-2 py-2">
          {summaries.map((summary) => (
            <li key={summary.id}>
              <button
                type="button"
                onClick={() => select(summary.id)}
                className={`w-full rounded-lg border px-3 py-2 text-left hover:bg-hover ${summary.id === selectedId ? 'border-accent bg-accent-soft/30' : 'border-border'}`}
              >
                <div className="truncate text-sm text-ink">{summary.job.title}</div>
                <div className="mt-0.5 truncate text-xs text-ink-2">{summary.job.company}</div>
                <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-xs text-ink-3">
                  <span>{t('resume.tailored.revision', { n: summary.revision })}</span>
                  <span>{t('resume.tailored.blocks', { n: summary.block_count })}</span>
                  <span className="ml-auto">{formatTime(summary.updated_at)}</span>
                </div>
                <div className="mt-0.5 truncate font-mono text-xs text-ink-3" title={summary.file_name}>
                  {summary.file_name}
                </div>
              </button>
            </li>
          ))}
        </ul>
      </aside>

      <section className="flex min-w-0 flex-1 flex-col">
        {view === null || drafts === null ? (
          <div className="flex flex-1 items-center justify-center text-sm text-ink-3">
            {detailLoading ? t('common.loading') : detailError ? t('resume.tailored.loadFailed', { message: detailError }) : t('resume.tailored.emptyDetail')}
          </div>
        ) : (
          <>
            <header className="shrink-0 border-b border-border px-4 py-3">
              <div className="flex items-start gap-3">
                <div className="min-w-0 flex-1">
                  <h3 className="truncate text-base font-semibold text-ink">{view.job.title}</h3>
                  <div className="text-xs text-ink-3">{[view.job.company, view.job.city, view.job.salary_text].filter(Boolean).join(' · ')}</div>
                  <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-xs text-ink-3">
                    <span>{t('resume.tailored.revision', { n: view.revision })}</span>
                    <span>{t('resume.tailored.blocks', { n: view.blocks.length })}</span>
                    <span>{t('resume.tailored.updatedAt', { time: formatTime(view.updated_at) })}</span>
                    {detailLoading ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" aria-label={t('common.loading')} /> : null}
                  </div>
                  <div className="mt-0.5 truncate font-mono text-xs text-ink-3" title={view.file_path ?? undefined}>
                    {view.file_name}
                  </div>
                </div>
                <div className="flex shrink-0 flex-wrap items-center justify-end gap-1.5">
                  <button type="button" onClick={() => onBackToJob(view.job_id)} className={BUTTON} title={t('resume.tailored.backToJobHint')}>
                    <Briefcase className="h-3.5 w-3.5" />
                    {t('resume.tailored.backToJob')}
                  </button>
                  {folder && window.bossagentDesktop ? (
                    <button type="button" onClick={openFolder} className={BUTTON} title={t('resume.tailored.openFolderHint', { folder })}>
                      <FolderOpen className="h-3.5 w-3.5" />
                      {t('resume.tailored.openFolder')}
                    </button>
                  ) : null}
                  <button type="button" onClick={() => onOpenReview(view.job_id)} className={BUTTON} title={t('resume.tailored.showSuggestionsHint')}>
                    <MessageSquare className="h-3.5 w-3.5" />
                    {t('resume.tailored.showSuggestions')}
                  </button>
                </div>
              </div>
            </header>

            <TailoredEditor
              projectId={projectId}
              blocks={drafts}
              prev={view.blocks}
              problems={problems}
              flaggedId={saveError?.blockId ?? null}
              disabled={saving}
              updatedSeq={stream.profileUpdated?.seq ?? null}
              dataRevision={stream.dataRevision}
              onChange={setDrafts}
              onProfileRef={onProfileRef}
            />

            <footer className="shrink-0 border-t border-border px-4 py-2">
              {saveError ? <div className="mb-2 text-xs text-bad">{t('resume.tailored.saveFailed', { message: saveError.message })}</div> : null}
              <div className="flex flex-wrap items-center gap-2">
                <span className={`text-xs ${firstProblem ? 'text-bad' : 'text-ink-3'}`}>
                  {firstProblem
                    ? t(`resume.tailored.issue.${firstProblem.issue}`)
                    : dirty
                      ? t('resume.tailored.dirty')
                      : t('resume.tailored.clean')}
                </span>
                <button type="button" disabled={!dirty || saving || firstProblem !== null} onClick={() => void save()} className={`${PRIMARY} ml-auto`}>
                  {saving ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <Save className="h-3.5 w-3.5" />}
                  {t('common.save')}
                </button>
              </div>
            </footer>
          </>
        )}
      </section>
    </div>
  );
}
