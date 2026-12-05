// 简历与档案页（PRD F-03 / F-05 入口）：「档案」标签 = 左栏上传 + 版本历史（F-03-05）；右栏求职画像摘要（F-03-07）+ 档案项列表（F-03-04 / F-03-06）。
// 「建议审阅」标签 = components/resumes/ReviewPanel（M3，F-07-02 … F-07-04）；「定制简历」标签 = components/resumes/TailoredPanel（M3，F-07-04 / F-07-05）。
// 标签与选中目标提升到 App 级，便于聊天 / 抽屉 / 编辑器深链。
// 列表数据走 useProfile（状态 Tab + 类型筛选 + 游标翻页，`profile.updated` 到达时重拉）；写操作全部走 REST，结果经全局提示反馈。
// 解析触发（F-03-02）：上传成功 → 登记到 App 级待解析，Pi 就绪后 App 自动发送 /skill:resume-match；
// 未自动发出时这里显示「开始解析」；「生成求职画像」发送同一技能的流程 B。
// 定位（对话里点击 `[P-n]`）：读取该项 → 切到它的状态 Tab、清空类型筛选，并把它固定在列表顶部（不受翻页影响）；
// 项已被合并 / 拆分删除时只提示，不阻断（ARCH §13）。

import { useCallback, useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { FileText, LoaderCircle, Plus, RefreshCw, Sparkles } from 'lucide-react';
import { ApiError, api, errorMessage } from '../api';
import { Modal } from '../components/Modal';
import { PageHeader } from '../components/PageHeader';
import { ProfileItemList, type CardActions } from '../components/profile/ProfileItemList';
import { ProfileItemModal, type EditorState } from '../components/profile/ProfileItemModal';
import { ResumeTextDrawer } from '../components/profile/ResumeTextDrawer';
import { ResumeUploader } from '../components/profile/ResumeUploader';
import { ReviewPanel } from '../components/resumes/ReviewPanel';
import { TailoredPanel } from '../components/resumes/TailoredPanel';
import type { useAgentStream } from '../hooks/useAgentStream';
import { useProfile } from '../hooks/useProfile';
import type { useProjects } from '../hooks/useProjects';
import { PROFILE_PROMPT, dispositionAccepted, pendingParseForProject, type PendingParse } from '../profile/autoParse';
import { IDS_MAX, chunk, collectIds } from '../profile/batch';
import { BUTTON, CHIP, HINT, PRIMARY, SECTION } from '../profile/styles';
import { conversationSourceOf, type ConversationSource } from '../resumes/suggestions';
import type { ProfileItem, ProfileStatus, ProfileSummaryView, ResumeView } from '../types';
import { formatTime } from '../util';

export type ResumeTab = 'profile' | 'review' | 'tailored';

const RESUME_TABS: ResumeTab[] = ['profile', 'review', 'tailored'];

interface ResumeProps {
  projects: ReturnType<typeof useProjects>;
  stream: ReturnType<typeof useAgentStream>;
  tab: ResumeTab;
  onTabChange: (tab: ResumeTab) => void;
  onNotice: (message: string) => void;
  /** 待解析的上传（App 级，切页不丢）；Pi 就绪后 App 自动发送。 */
  pendingParse: PendingParse | null;
  parseSending: boolean;
  /** 上传成功 → 登记待解析（App 决定何时发送）。 */
  onParseRequested: (resume: ResumeView) => void;
  /** 「开始解析」：立即向 Agent 发送解析命令。 */
  onParseNow: () => void;
  /** 要定位的档案项 id（对话里点击 `[P-n]`）；读取完成后经 onFocusHandled 清除。 */
  focusItemId: number | null;
  onFocusHandled: () => void;
  /** 建议审阅要选中的岗位（工具卡片「去审阅」/ Agent 保存草案后）；处理完经 onReviewHandled 清除。 */
  reviewJobId: number | null;
  onReviewHandled: () => void;
  /** 定制简历要选中的简历 id（抽屉「定制简历」小节 / 工具卡片「打开」/ Agent 保存成功后）；处理完经 onTailoredHandled 清除。 */
  tailoredResumeId: number | null;
  onTailoredHandled: () => void;
  /** 定制简历编辑器「回到岗位」：切到岗位页并打开该岗位的抽屉。 */
  onBackToJob: (jobId: number) => void;
  /** 定制简历编辑器「查看建议」：切到「建议审阅」并选中该岗位。 */
  onOpenReview: (jobId: number) => void;
  /** 对话来源档案项的「查看来源消息」：切到对话页定位工具卡片。 */
  onShowSourceMessage: (source: ConversationSource) => void;
  /** 点击绑定芯片 `[P-n]`：切到档案标签定位。 */
  onProfileRef: (id: number) => void;
}

function yearsText(years: number): string {
  return Number.isInteger(years) ? String(years) : years.toFixed(1);
}

export function Resume({
  projects,
  stream,
  tab,
  onTabChange,
  onNotice,
  pendingParse,
  parseSending,
  onParseRequested,
  onParseNow,
  focusItemId,
  onFocusHandled,
  reviewJobId,
  onReviewHandled,
  tailoredResumeId,
  onTailoredHandled,
  onBackToJob,
  onOpenReview,
  onShowSourceMessage,
  onProfileRef,
}: ResumeProps) {
  const { t } = useTranslation();
  const projectId = projects.projectId;
  const currentPendingParse = pendingParseForProject(pendingParse, projectId);
  const agentStatus = stream.snapshot?.status ?? 'idle';
  const canSend = agentStatus === 'ready' && stream.connection === 'open';
  const [profileSending, setProfileSending] = useState(false);
  // 档案项列表自己的状态 Tab（待确认 / 已确认 / 已拒绝），与页面级标签（档案 / 建议审阅）区分
  const [statusTab, setStatusTab] = useState<ProfileStatus>('pending');
  const [kind, setKind] = useState('');
  const [selected, setSelected] = useState<number[]>([]);
  const [busyIds, setBusyIds] = useState<ReadonlySet<number>>(() => new Set());
  const [batchBusy, setBatchBusy] = useState(false);
  const [editor, setEditor] = useState<EditorState | null>(null);
  const [confirmAllOpen, setConfirmAllOpen] = useState(false);
  const [viewer, setViewer] = useState<{ resume: ResumeView; highlight: Record<string, unknown> | null } | null>(null);
  const [resumes, setResumes] = useState<ResumeView[]>([]);
  const [resumesLoading, setResumesLoading] = useState(false);
  const [resumesError, setResumesError] = useState<string | null>(null);
  const [resumesNonce, setResumesNonce] = useState(0);
  const [summary, setSummary] = useState<ProfileSummaryView | null>(null);
  const [summaryError, setSummaryError] = useState<string | null>(null);
  const [summaryNonce, setSummaryNonce] = useState(0);
  const [focusedItem, setFocusedItem] = useState<ProfileItem | null>(null);
  const updatedSeq = stream.profileUpdated?.seq ?? null;
  const list = useProfile(projectId, { status: statusTab, kind }, updatedSeq, stream.dataRevision);

  useEffect(() => {
    if (projectId === null) {
      setResumes([]);
      setResumesError(null);
      setResumesLoading(false);
      return undefined;
    }
    let cancelled = false;
    setResumesLoading(true);
    api.resumes
      .list(projectId)
      .then((items) => {
        if (cancelled) return;
        setResumes(items);
        setResumesError(null);
        setResumesLoading(false);
      })
      .catch((e: unknown) => {
        if (cancelled) return;
        setResumesError(errorMessage(e));
        setResumesLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [projectId, resumesNonce]);

  // 画像摘要只由已确认项构成：任何档案变更（本页或 Agent）后重拉
  useEffect(() => {
    if (projectId === null) {
      setSummary(null);
      setSummaryError(null);
      return undefined;
    }
    let cancelled = false;
    api.profile
      .summary(projectId)
      .then((view) => {
        if (cancelled) return;
        setSummary(view);
        setSummaryError(null);
      })
      .catch((e: unknown) => {
        if (cancelled) return;
        setSummaryError(errorMessage(e));
      });
    return () => {
      cancelled = true;
    };
  }, [projectId, updatedSeq, stream.dataRevision, summaryNonce]);

  // 换方向：勾选 / 编辑器 / 抽屉 / 二次确认 / 定位都只对旧方向有意义
  useEffect(() => {
    setSelected([]);
    setEditor(null);
    setViewer(null);
    setConfirmAllOpen(false);
    setFocusedItem(null);
  }, [projectId]);

  /** 对话里点击 `[P-n]`：读取该项，切到它的状态 Tab 并清空类型筛选，固定在列表顶部。 */
  useEffect(() => {
    if (focusItemId === null || projectId === null) return undefined;
    let cancelled = false;
    api.profile
      .get(focusItemId, projectId)
      .then((item) => {
        if (cancelled) return;
        setStatusTab(item.status);
        setKind('');
        setSelected([]);
        setFocusedItem(item);
        onFocusHandled();
      })
      .catch((e: unknown) => {
        if (cancelled) return;
        setFocusedItem(null);
        onNotice(
          e instanceof ApiError && e.code === 'NOT_FOUND'
            ? t('resume.focus.missing', { ref: `[P-${focusItemId}]` })
            : t('resume.actions.failed', { message: errorMessage(e) }),
        );
        onFocusHandled();
      });
    return () => {
      cancelled = true;
    };
  }, [focusItemId, projectId, onFocusHandled, onNotice, t]);

  const reloadResumes = useCallback(() => setResumesNonce((n) => n + 1), []);

  /** 定位卡片在本页被操作（确认 / 编辑 / 合并 / 拆分）后重读；项已被删除则撤下卡片。 */
  const refreshFocused = useCallback(
    async (id: number) => {
      if (projectId === null) return;
      try {
        setFocusedItem(await api.profile.get(id, projectId));
      } catch {
        setFocusedItem(null);
      }
    },
    [projectId],
  );

  if (projectId === null) {
    return (
      <div className="flex h-full flex-col">
        <PageHeader title={t('resume.title')} />
        <div className="p-6 text-sm text-ink-3">{t('resume.noProject')}</div>
      </div>
    );
  }

  const markBusy = (ids: number[], on: boolean) =>
    setBusyIds((prev) => {
      const next = new Set(prev);
      ids.forEach((id) => (on ? next.add(id) : next.delete(id)));
      return next;
    });

  /** 单项写操作：标记忙碌 → REST → 提示并重拉列表；失败只提示，不改本地状态。 */
  const run = async (ids: number[], done: string, action: () => Promise<unknown>) => {
    markBusy(ids, true);
    try {
      await action();
      onNotice(done);
      setSelected((prev) => prev.filter((id) => !ids.includes(id)));
      list.reload();
      if (focusedItem && ids.includes(focusedItem.id)) await refreshFocused(focusedItem.id);
    } catch (e) {
      onNotice(t('resume.actions.failed', { message: errorMessage(e) }));
    } finally {
      markBusy(ids, false);
    }
  };

  const changeStatusTab = (next: ProfileStatus) => {
    setStatusTab(next);
    setSelected([]);
  };

  const changeKind = (next: string) => {
    setKind(next);
    setSelected([]);
  };

  const toggleSelect = (id: number) => setSelected((prev) => (prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id]));

  const openMerge = () => {
    const items = list.items.filter((item) => selected.includes(item.id));
    if (items.length < 2 || items.some((item) => item.kind !== items[0].kind)) return;
    setEditor({ mode: 'merge', items });
  };

  /** 「全部确认」覆盖当前筛选之外的全部待确认项：先把 id 取全，再按服务端上限分批提交。 */
  const confirmAll = async () => {
    setBatchBusy(true);
    try {
      const ids = await collectIds((cursor) => api.profile.list({ status: 'pending', limit: IDS_MAX, cursor }, projectId));
      let confirmed = 0;
      for (const batch of chunk(ids, IDS_MAX)) {
        confirmed += (await api.profile.confirm(batch, projectId)).confirmed;
      }
      onNotice(t('resume.actions.confirmDone', { n: confirmed }));
    } catch (e) {
      onNotice(t('resume.actions.failed', { message: errorMessage(e) }));
    } finally {
      setConfirmAllOpen(false);
      setBatchBusy(false);
      setSelected([]);
      list.reload();
    }
  };

  const showQuote = async (item: ProfileItem) => {
    if (item.resume_id === null) return;
    try {
      const known = resumes.find((resume) => resume.id === item.resume_id);
      const resume = known ?? (await api.resumes.get(item.resume_id, projectId));
      setViewer({ resume, highlight: item.source_ref });
    } catch (e) {
      onNotice(t('resume.actions.failed', { message: errorMessage(e) }));
    }
  };

  const onUploaded = (resume: ResumeView) => {
    reloadResumes();
    // 无文本层（扫描件）不触发解析
    if (!resume.needs_ocr) onParseRequested(resume);
    onNotice(
      resume.needs_ocr
        ? t('resume.upload.uploadedNeedsOcr', { version: resume.version })
        : t('resume.upload.uploaded', { name: resume.file_name, version: resume.version }),
    );
  };

  /** 「生成求职画像」：技能流程 B（读取已确认档案 → 建议关键词 / 城市 / 薪资 → 需确认写入配置）。 */
  const sendProfilePrompt = async () => {
    if (!canSend || profileSending) return;
    setProfileSending(true);
    try {
      const { disposition } = await api.agent.prompt(PROFILE_PROMPT);
      onNotice(dispositionAccepted(disposition) ? t('resume.parse.profileSent') : t('resume.parse.profileUnaccepted', { disposition }));
    } catch (e) {
      onNotice(t('resume.parse.failed', { message: errorMessage(e) }));
    } finally {
      setProfileSending(false);
    }
  };

  const onSaved = (message: string) => {
    setEditor(null);
    setSelected([]);
    onNotice(message);
    list.reload();
    // 编辑 / 合并 / 拆分可能改到或删掉定位卡片对应的那一项
    if (focusedItem) void refreshFocused(focusedItem.id);
  };

  const card: CardActions = {
    onEdit: (item) => setEditor({ mode: 'edit', item }),
    onConfirm: (item) => void run([item.id], t('resume.actions.confirmDone', { n: 1 }), () => api.profile.confirm([item.id], projectId)),
    onReject: (item) => void run([item.id], t('resume.actions.rejectDone', { n: 1 }), () => api.profile.reject([item.id], projectId)),
    onRestore: (item) => void run([item.id], t('resume.actions.restoreDone'), () => api.profile.patch(item.id, { status: 'pending' }, projectId)),
    onSplit: (item) => setEditor({ mode: 'split', item }),
    onShowQuote: (item) => void showQuote(item),
    onShowSource: (item) => {
      const source = conversationSourceOf(item);
      if (source) onShowSourceMessage(source);
    },
  };

  const pendingTotal = list.counts?.pending ?? 0;

  return (
    <div className="flex h-full flex-col">
      <PageHeader title={t('resume.title')}>
        {tab === 'profile' ? (
          <>
            {currentPendingParse ? (
              <button
                type="button"
                disabled={!canSend || parseSending}
                onClick={onParseNow}
                className={PRIMARY}
                title={canSend ? t('resume.parse.startHint') : t('chat.placeholderNotReady')}
              >
                {parseSending ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <Sparkles className="h-3.5 w-3.5" />}
                {t('resume.parse.start')}
              </button>
            ) : null}
            <button
              type="button"
              disabled={!canSend || profileSending}
              onClick={() => void sendProfilePrompt()}
              className={BUTTON}
              title={canSend ? t('resume.parse.profileHint') : t('chat.placeholderNotReady')}
            >
              {profileSending ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <Sparkles className="h-3.5 w-3.5" />}
              {t('resume.parse.profile')}
            </button>
            <button type="button" onClick={() => setEditor({ mode: 'create' })} className={BUTTON}>
              <Plus className="h-3.5 w-3.5" />
              {t('resume.actions.create')}
            </button>
          </>
        ) : null}
      </PageHeader>
      <div className="flex items-center gap-1 border-b border-border px-4 py-2" role="tablist">
        {RESUME_TABS.map((key) => (
          <button
            key={key}
            type="button"
            role="tab"
            aria-selected={tab === key}
            onClick={() => onTabChange(key)}
            className={`rounded-md px-2 py-1 text-xs ${tab === key ? 'bg-accent-soft font-medium text-accent' : 'text-ink-2 hover:bg-hover hover:text-ink'}`}
          >
            {t(`resume.tabs.${key}`)}
          </button>
        ))}
      </div>
      {tab === 'profile' && currentPendingParse && !canSend ? (
        <div className="mx-4 mt-2 rounded-lg border border-warn/40 bg-warn-soft px-3 py-2 text-xs text-warn">
          {t('resume.parse.waiting', { version: currentPendingParse.version, status: t(`status.${agentStatus}`) })}
        </div>
      ) : null}
      {tab === 'review' ? (
        <ReviewPanel projectId={projectId} stream={stream} onNotice={onNotice} reviewJobId={reviewJobId} onReviewHandled={onReviewHandled} onProfileRef={onProfileRef} />
      ) : tab === 'tailored' ? (
        <TailoredPanel
          projectId={projectId}
          stream={stream}
          onNotice={onNotice}
          tailoredResumeId={tailoredResumeId}
          onTailoredHandled={onTailoredHandled}
          onProfileRef={onProfileRef}
          onBackToJob={onBackToJob}
          onOpenReview={onOpenReview}
        />
      ) : (
        <div className="flex min-h-0 flex-1">
          <aside className="flex w-72 shrink-0 flex-col overflow-y-auto border-r border-border">
            <div className="border-b border-border p-4">
              <ResumeUploader projectId={projectId} disabled={false} onUploaded={onUploaded} />
            </div>
            <div className="p-4">
              <div className="flex items-center justify-between">
                <h3 className={SECTION}>{t('resume.upload.title')}</h3>
                <button type="button" disabled={resumesLoading} onClick={reloadResumes} className="p-1 text-ink-3 hover:text-ink" title={t('jobs.filter.refresh')}>
                  <RefreshCw className={`h-3.5 w-3.5 ${resumesLoading ? 'animate-spin' : ''}`} />
                </button>
              </div>
              {resumesError ? <div className="mt-2 text-xs text-bad">{t('resume.upload.loadFailed', { message: resumesError })}</div> : null}
              {!resumesError && resumes.length === 0 ? (
                <div className="mt-2 text-xs text-ink-3">{resumesLoading ? t('common.loading') : t('resume.upload.empty')}</div>
              ) : null}
              <ul className="mt-2 space-y-1.5">
                {resumes.map((resume, index) => (
                  <li key={resume.id} className="rounded-lg border border-border bg-canvas p-2.5">
                    <div className="flex items-center gap-2">
                      <span className="font-mono text-xs text-accent">v{resume.version}</span>
                      {index === 0 ? <span className="rounded-full bg-ok-soft px-1.5 py-0 text-[11px] text-ok">{t('resume.upload.latest')}</span> : null}
                      <span className="ml-auto text-xs uppercase text-ink-3">{resume.format}</span>
                    </div>
                    <div className="mt-1 truncate text-xs text-ink-2" title={resume.file_name}>
                      {resume.file_name}
                    </div>
                    <div className="mt-0.5 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-xs text-ink-3">
                      <span>{t('resume.upload.columns.chars', { n: resume.text_chars })}</span>
                      <span>{formatTime(resume.created_at)}</span>
                      {resume.needs_ocr ? <span className="rounded-full bg-warn-soft px-1.5 py-0 text-[11px] text-warn">{t('resume.upload.needsOcr')}</span> : null}
                    </div>
                    {resume.needs_ocr ? <div className="mt-1 text-xs text-warn">{t('resume.upload.needsOcrHint')}</div> : null}
                    <button type="button" onClick={() => setViewer({ resume, highlight: null })} className={`${BUTTON} mt-2`}>
                      <FileText className="h-3.5 w-3.5" />
                      {t('resume.upload.viewText')}
                    </button>
                  </li>
                ))}
              </ul>
            </div>
          </aside>

          <div className="flex min-w-0 flex-1 flex-col">
            <section className="border-b border-border px-4 py-3">
              <div className="flex items-center gap-2">
                <h3 className={SECTION}>{t('resume.summary.title')}</h3>
                <button
                  type="button"
                  onClick={() => setSummaryNonce((n) => n + 1)}
                  className="p-1 text-ink-3 hover:text-ink"
                  title={t('jobs.filter.refresh')}
                >
                  <RefreshCw className="h-3.5 w-3.5" />
                </button>
                <span className={HINT}>{t('resume.summary.hint')}</span>
              </div>
              {summaryError ? <div className="mt-1 text-xs text-bad">{t('resume.summary.loadFailed', { message: summaryError })}</div> : null}
              {!summaryError && summary === null ? <div className="mt-1 text-xs text-ink-3">{t('resume.summary.empty')}</div> : null}
              {summary ? (
                <dl className="mt-2 grid grid-cols-[5.5rem_1fr] gap-x-3 gap-y-1 text-sm">
                  <dt className="text-ink-3">{t('resume.summary.skills')}</dt>
                  <dd className="flex min-w-0 flex-wrap gap-1">
                    {summary.skills.length === 0 ? <span className="text-ink-3">—</span> : summary.skills.map((skill) => <span key={skill} className={CHIP}>{skill}</span>)}
                  </dd>
                  <dt className="text-ink-3">{t('resume.summary.years')}</dt>
                  <dd className="text-ink">{summary.years === null ? <span className="text-ink-3">—</span> : t('resume.summary.yearsValue', { years: yearsText(summary.years) })}</dd>
                  <dt className="text-ink-3">{t('resume.summary.education')}</dt>
                  <dd className="text-ink">{summary.education ? summary.education.label : <span className="text-ink-3">—</span>}</dd>
                </dl>
              ) : null}
            </section>
            <ProfileItemList
              list={list}
              tab={statusTab}
              onTabChange={changeStatusTab}
              kind={kind}
              onKindChange={changeKind}
              selected={selected}
              onToggleSelect={toggleSelect}
              onMerge={openMerge}
              onConfirmAll={() => setConfirmAllOpen(true)}
              busyIds={busyIds}
              card={card}
              pinned={focusedItem ? { item: focusedItem, onDismiss: () => setFocusedItem(null) } : null}
            />
          </div>

          {viewer ? <ResumeTextDrawer resume={viewer.resume} projectId={projectId} highlight={viewer.highlight} onClose={() => setViewer(null)} /> : null}
        </div>
      )}

      {editor ? <ProfileItemModal editor={editor} projectId={projectId} onClose={() => setEditor(null)} onSaved={onSaved} /> : null}

      {confirmAllOpen ? (
        <Modal
          title={t('resume.items.confirmAllTitle')}
          onClose={() => setConfirmAllOpen(false)}
          footer={
            <div className="flex justify-end gap-2">
              <button type="button" disabled={batchBusy} onClick={() => setConfirmAllOpen(false)} className={BUTTON}>
                {t('common.cancel')}
              </button>
              <button type="button" disabled={batchBusy} onClick={() => void confirmAll()} className={PRIMARY}>
                {batchBusy ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : null}
                {t('resume.items.confirmAllAction', { n: pendingTotal })}
              </button>
            </div>
          }
        >
          <div className="text-sm text-ink-2">{t('resume.items.confirmAllBody', { n: pendingTotal })}</div>
          <div className="mt-2 text-xs text-ink-3">{t('resume.items.confirmAllHint')}</div>
        </Modal>
      ) : null}
    </div>
  );
}
