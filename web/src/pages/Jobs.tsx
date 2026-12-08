// 岗位库页面（PRD F-06-01）：筛选栏 + 列表（游标翻页）+ 详情抽屉（JobDrawer）。
// 数据：GET /api/jobs（筛选 / 排序 / cursor）；`/ws/agent` 的 jobs.updated 在采集每批入库 / 档案重评 / 候选与评估写入后到达——
// 节流刷新首页并校准已加载列表（mergeFresh），顶栏按原因显示最近一次更新（ARCH §5「UI 以 jobs.updated 提示评分已更新」）。
// 顶栏入口（F-02-01/03/05）：登录态徽章 → LoginDialog；「采集配置」→ CollectionConfigForm；「启动采集」；
// 最近一次采集留下断点快照时出现「继续处理未入库岗位」。「分析新增」（F-05-03）把提示预填到对话输入框，由用户发送。
// 选中岗位提升到 App（M3）：定制简历编辑器「回到岗位」从别的页面打开这里的抽屉；抽屉里的入口交回 App 处理（固定岗位 / 建议审阅 / 定制简历 / 面试页）。
// 会话未读（M6，PRD F-06）：`useConversationUnread` 给出岗位 id → HR 未读条数，列表行显示「HR 新消息 ×N」；抽屉读到详情后清零。

import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { ListRestart, LoaderCircle, Play, RefreshCw, RotateCcw, Search, SlidersHorizontal, Sparkles, UserRoundCheck, X } from 'lucide-react';
import { ApiError, api, errorMessage } from '../api';
import type { TranslateFn } from '../agent/ready';
import { CollectionConfigForm } from '../components/CollectionConfigForm';
import { JobDrawer } from '../components/JobDrawer';
import { LoginDialog } from '../components/LoginDialog';
import { PageHeader } from '../components/PageHeader';
import { LoginStatusBadge } from '../components/StatusBadge';
import { unreadCount, type UnreadMap } from '../conversations/unread';
import type { JobsUpdated, useAgentStream } from '../hooks/useAgentStream';
import { useConversationUnread } from '../hooks/useConversationUnread';
import type { useProjects } from '../hooks/useProjects';
import { isTerminal, type TaskStream } from '../hooks/useTaskStream';
import { brandText, formatScore, locationText, scoreTone } from '../jobs/display';
import { interviewSeqForJob } from '../interviews/progress';
import type { UiWriteArgs } from '../messaging/write';
import {
  buildQuery,
  DEFAULT_FILTER,
  DEGREE_OPTIONS,
  EXPERIENCE_OPTIONS,
  isDefaultFilter,
  LIVE_STATUS_OPTIONS,
  mergeFresh,
  mergePage,
  PAGE_SIZE,
  SCORE_MIN_OPTIONS,
  SORT_OPTIONS,
} from '../jobs/jobsQuery';
import type { JobsFilter } from '../jobs/jobsQuery';
import { findPartialFile, startErrorKey } from '../collection/configForm';
import { savedTailoredFromRun } from '../resumes/tailored';
import type { JobBrief, JobCard, JobsFilterMeta, TaskView } from '../types';
import { formatTime } from '../util';

interface JobsProps {
  projects: ReturnType<typeof useProjects>;
  stream: ReturnType<typeof useAgentStream>;
  /** 全局任务流：登录态徽章、运行中禁用再次启动、终态后刷新可续采的快照。 */
  tasks: TaskStream;
  onNotice: (message: string) => void;
  onOpenSettings: () => void;
  /** 「分析新增」：切到对话页并预填消息（只预填，不自动发送）。 */
  onOpenChat: (text: string) => void;
  /** 抽屉里点击评估的 `[P-n]` 引用：切到档案页定位。 */
  onProfileRef: (id: number) => void;
  /** 选中的岗位（App 级，定制简历编辑器「回到岗位」会从别的页面设置）。 */
  selectedJobId: number | null;
  onSelect: (id: number | null) => void;
  /** 抽屉「与 Agent 讨论」/「生成定制简历」/「让 Agent 起草」/「模拟面试」：把岗位固定到对话（后几者同时预填文本）。 */
  onDiscuss: (job: JobBrief, draft?: string) => void;
  /** 抽屉「模拟面试记录」小节（M5）：切到面试页并定位这场。 */
  onOpenInterview: (interviewId: number) => void;
  /** 抽屉「建议审阅」：切到「简历 → 建议审阅」并选中该岗位。 */
  onOpenReview: (jobId: number) => void;
  /** 抽屉「定制简历」小节：切到「简历 → 定制简历」并选中该份。 */
  onOpenTailored: (resumeId: number) => void;
  /** 抽屉「与 HR 沟通」（M4）：平台写预览出票后登记到 App（批准后由界面执行）。 */
  onWriteTicket: (ticketId: string, args: UiWriteArgs) => void;
  /** 出票后切到对话页的确认卡片。 */
  onShowTickets: () => void;
}

/** 筛选变化后防抖，避免关键词每敲一键发一次请求。 */
const FILTER_DEBOUNCE_MS = 300;
/** 采集时每批入库都发 jobs.updated：首页刷新按此节流（尾沿触发，最后一批不会丢）。 */
const REFRESH_THROTTLE_MS = 3000;

/** 顶栏常驻提示：按 jobs.updated 的原因给出文案（采集入库 / 档案重评 / 候选 / 评估）。 */
function updatedChipText(event: JobsUpdated, t: TranslateFn): string {
  switch (event.reason) {
    case 'collection':
      return t('jobs.ingested', { inserted: event.inserted, updated: event.updated });
    case 'rescore':
      return t('jobs.rescored', { n: event.updated });
    case 'candidate':
      return t('jobs.candidate.updated');
    case 'assessment':
      return t('jobs.updatedAssessment', { n: event.updated });
    default:
      return t('jobs.updatedGeneric');
  }
}

const INPUT = 'rounded-md border border-border bg-canvas px-2 py-1.5 text-sm text-ink';
const SELECT = 'rounded-md border border-border bg-canvas px-2 py-1.5 text-ink';
const CHIP = 'rounded-full border border-border bg-canvas px-1.5 py-0 text-xs text-ink-3';
/** 「HR 新消息 ×N」（M6，PRD F-06）：岗位行与抽屉沟通小节共用。 */
const UNREAD_CHIP = 'rounded-full bg-warn-soft px-1.5 py-0 text-xs font-medium text-warn';
const BUTTON = 'inline-flex items-center gap-1 rounded-md border border-border bg-raised px-2 py-1 text-xs text-ink-2 hover:bg-hover hover:text-ink disabled:cursor-default disabled:opacity-50';
const PRIMARY = 'inline-flex items-center gap-1 rounded-md bg-accent px-2.5 py-1 text-xs font-medium text-white hover:bg-accent-hover disabled:cursor-default disabled:opacity-50';

export function Jobs({ projects, stream, tasks, onNotice, onOpenSettings, onOpenChat, onProfileRef, selectedJobId, onSelect, onDiscuss, onOpenInterview, onOpenReview, onOpenTailored, onWriteTicket, onShowTickets }: JobsProps) {
  const { t } = useTranslation();
  const projectId = projects.projectId;
  const current = projects.current;
  const [filter, setFilter] = useState<JobsFilter>(DEFAULT_FILTER);
  const [applied, setApplied] = useState<JobsFilter>(DEFAULT_FILTER);
  const [meta, setMeta] = useState<JobsFilterMeta | null>(null);
  const [items, setItems] = useState<JobCard[]>([]);
  const [total, setTotal] = useState(0);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const selectedId = selectedJobId;
  const setSelectedId = onSelect;
  const [loginOpen, setLoginOpen] = useState(false);
  const [configOpen, setConfigOpen] = useState(false);
  const [starting, setStarting] = useState<'' | 'collect' | 'resume'>('');
  const [actionError, setActionError] = useState<{ text: string; toSettings: boolean } | null>(null);
  const [partial, setPartial] = useState<{ file: string; pending: number } | null>(null);
  // 换筛选 / 方向后迟到的翻页 / 刷新响应不得混入新列表
  const listGenerationRef = useRef(0);
  const projectIdRef = useRef(projectId);
  projectIdRef.current = projectId;
  const appliedRef = useRef(applied);
  appliedRef.current = applied;
  const lastRefreshRef = useRef(0);
  // 挂载时已存在的事件由首页请求覆盖，不重复刷新
  const mountedSeqRef = useRef(stream.jobsUpdated?.seq ?? null);

  const liveError = buildQuery(filter).error;
  const jobsUpdated = stream.jobsUpdated;
  const tailoredSaveKey = Object.entries(stream.toolRuns)
    .filter(([, run]) => savedTailoredFromRun(run)?.jobId === selectedId)
    .map(([toolCallId]) => toolCallId)
    .sort()
    .join(',');
  const loginState = tasks.loginState;
  const running = tasks.task !== null && !isTerminal(tasks.task.status);
  // 会话未读（M6）：列表行徽标 + 抽屉沟通小节；抽屉读到详情后由它清掉该岗位
  const conversationUnread = useConversationUnread(stream, projectId);

  // 筛选项元数据：筛选栏只取城市列表（其余下拉用固定 BOSS 标签），采集配置表单用城市码与筛选项；
  // 拉取失败时城市退化为文本框，配置表单可重试
  const loadMeta = useCallback(() => {
    api.jobs
      .filtersMeta()
      .then(setMeta)
      .catch(() => undefined);
  }, []);

  useEffect(() => {
    loadMeta();
  }, [loadMeta]);

  // 可续采的断点快照：进入页面 / 切方向 / 任务终结后读历史任务（服务端 404 为准）
  const terminalTaskId = tasks.task && isTerminal(tasks.task.status) ? tasks.task.id : 0;
  useEffect(() => {
    if (projectId === null) {
      setPartial(null);
      return undefined;
    }
    let cancelled = false;
    api.tasks
      .list(projectId)
      .then((history: TaskView[]) => {
        if (!cancelled) setPartial(findPartialFile(history));
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [projectId, terminalTaskId]);

  useEffect(() => {
    const timer = window.setTimeout(() => setApplied(filter), FILTER_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [filter]);

  // 首页列表：方向 / 生效筛选变化时重拉；校验失败时保留旧列表，由筛选栏提示
  useEffect(() => {
    // 包括早退路径：旧首页 / 翻页 / 节流刷新都不能再写入新筛选的列表。
    const generation = ++listGenerationRef.current;
    if (projectId === null) {
      setItems([]);
      setTotal(0);
      setNextCursor(null);
      setLoading(false);
      return undefined;
    }
    const { query, error: queryError } = buildQuery(applied);
    if (queryError) {
      setLoading(false);
      return undefined;
    }
    let cancelled = false;
    setLoading(true);
    api.jobs
      .list({ ...query, limit: PAGE_SIZE }, projectId)
      .then((page) => {
        if (cancelled || generation !== listGenerationRef.current) return;
        setItems(page.items);
        setTotal(page.total);
        setNextCursor(page.next_cursor);
        setError(null);
        setLoading(false);
      })
      .catch((e: unknown) => {
        if (cancelled || generation !== listGenerationRef.current) return;
        setError(errorMessage(e));
        setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [projectId, applied, stream.dataRevision]);

  // jobs.updated：节流重拉首页，新岗位插前、已加载岗位就地刷新；入库提示常驻顶栏
  useEffect(() => {
    const event = jobsUpdated;
    if (event === null || projectIdRef.current === null || event.seq === mountedSeqRef.current) return undefined;
    const targetProject = projectIdRef.current;
    const elapsed = Date.now() - lastRefreshRef.current;
    const refresh = () => {
      lastRefreshRef.current = Date.now();
      const { query, error: queryError } = buildQuery(appliedRef.current);
      if (queryError) return;
      const generation = listGenerationRef.current;
      api.jobs
        .list({ ...query, limit: PAGE_SIZE }, targetProject)
        .then((page) => {
          if (projectIdRef.current !== targetProject || generation !== listGenerationRef.current) return;
          setItems((previous) => mergeFresh(previous, page.items));
          setTotal(page.total);
        })
        .catch(() => undefined);
    };
    if (elapsed >= REFRESH_THROTTLE_MS) {
      refresh();
      return undefined;
    }
    const timer = window.setTimeout(refresh, REFRESH_THROTTLE_MS - elapsed);
    return () => window.clearTimeout(timer);
  }, [jobsUpdated]);

  const loadMore = useCallback(async () => {
    if (nextCursor === null || loadingMore || projectId === null) return;
    const { query, error: queryError } = buildQuery(appliedRef.current);
    if (queryError) return;
    const generation = listGenerationRef.current;
    setLoadingMore(true);
    try {
      const page = await api.jobs.list({ ...query, limit: PAGE_SIZE, cursor: nextCursor }, projectId);
      if (generation !== listGenerationRef.current) return;
      setItems((previous) => mergePage(previous, page.items));
      setTotal(page.total);
      setNextCursor(page.next_cursor);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setLoadingMore(false);
    }
  }, [nextCursor, loadingMore, projectId]);

  /** 详情读取成功（服务端已清零 is_new）：列表同步去掉「新」标记。 */
  const markViewed = useCallback((id: number) => {
    setItems((previous) => previous.map((job) => (job.id === id ? { ...job, is_new: false } : job)));
  }, []);

  const update = (patch: Partial<JobsFilter>) => setFilter((previous) => ({ ...previous, ...patch }));
  const refetch = () => setApplied((previous) => ({ ...previous }));

  /** 启动类失败的文案：已知码本地化并附服务端说明，其余直接显示 message。 */
  const failureText = (e: unknown): string => {
    const key = e instanceof ApiError ? startErrorKey(e.code) : null;
    return key ? t(key, { message: errorMessage(e) }) : errorMessage(e);
  };

  /** 启动类失败：已知码本地化并附服务端说明；配置不完整 → 打开配置表单，登录态缺失 → 打开登录对话框，端口被占 → 提供设置入口。 */
  const handleStartError = (e: unknown) => {
    const code = e instanceof ApiError ? e.code : '';
    setActionError({ text: failureText(e), toSettings: code === 'CDP_PORT_IN_USE' });
    if (code === 'VALIDATION') setConfigOpen(true);
    else if (code === 'LOGIN_REQUIRED') setLoginOpen(true);
  };

  const startCollection = async () => {
    if (projectId === null || running || starting) return;
    setStarting('collect');
    setActionError(null);
    try {
      await api.tasks.startCollection(projectId);
      onNotice(t('collection.started'));
    } catch (e) {
      handleStartError(e);
    } finally {
      setStarting('');
    }
  };

  const resumePartial = async () => {
    if (projectId === null || partial === null || running || starting) return;
    setStarting('resume');
    setActionError(null);
    try {
      await api.tasks.processPartial(partial.file, projectId);
      onNotice(t('collection.resumeStarted'));
    } catch (e) {
      // 快照已被删除（别处续采完 / 手工清理）：不再提示可续采
      if (e instanceof ApiError && e.code === 'NOT_FOUND') {
        setPartial(null);
        onNotice(failureText(e));
      } else {
        handleStartError(e);
      }
    } finally {
      setStarting('');
    }
  };

  if (projectId === null) {
    return (
      <div className="flex h-full flex-col">
        <PageHeader title={t('jobs.title')} />
        <div className="p-6 text-sm text-ink-3">{t('jobs.noProject')}</div>
      </div>
    );
  }

  const loginStatus = loginState?.status ?? null;
  const startBusy = running || starting !== '';

  return (
    <div className="flex h-full flex-col">
      <PageHeader title={t('jobs.title')}>
        {jobsUpdated ? (
          <span
            className={`rounded-full px-2 py-0.5 text-xs ${jobsUpdated.reason === 'collection' ? 'bg-ok-soft text-ok' : 'bg-accent-soft text-accent'}`}
            title={t('jobs.updatedHint')}
          >
            {updatedChipText(jobsUpdated, (key, options) => t(key, options))}
          </span>
        ) : null}
        <span className="text-xs text-ink-3">{loading ? t('common.loading') : t('jobs.total', { total })}</span>
        <button type="button" onClick={refetch} disabled={loading} className={BUTTON} title={t('jobs.filter.refresh')}>
          <RefreshCw className={`h-3.5 w-3.5 ${loading ? 'animate-spin' : ''}`} />
        </button>
        {loginStatus ? (
          <button type="button" onClick={() => setLoginOpen(true)} className="rounded-full disabled:cursor-default disabled:opacity-50" disabled={running} title={t('login.title')}>
            <LoginStatusBadge status={loginStatus} label={t(`settings.login.status.${loginStatus}`, { defaultValue: loginStatus })} />
          </button>
        ) : (
          <button type="button" onClick={() => setLoginOpen(true)} disabled={running} className={BUTTON}>
            <UserRoundCheck className="h-3.5 w-3.5" />
            {t('collection.login')}
          </button>
        )}
        <button type="button" onClick={() => setConfigOpen(true)} className={BUTTON}>
          <SlidersHorizontal className="h-3.5 w-3.5" />
          {t('collection.config')}
        </button>
        {partial ? (
          <button
            type="button"
            onClick={() => void resumePartial()}
            disabled={startBusy}
            className={`${BUTTON} border-warn/40 text-warn hover:bg-warn-soft hover:text-warn`}
            title={t('collection.resumeHint', { n: partial.pending })}
          >
            {starting === 'resume' ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <ListRestart className="h-3.5 w-3.5" />}
            {t('collection.resume')}
          </button>
        ) : null}
        <button
          type="button"
          onClick={() => void startCollection()}
          disabled={startBusy}
          className={PRIMARY}
          title={running ? t('collection.busy') : t('collection.startHint')}
        >
          {starting === 'collect' ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <Play className="h-3.5 w-3.5 fill-current" />}
          {t('collection.start')}
        </button>
        <button type="button" onClick={() => onOpenChat(t('jobs.analyzeNewPrompt'))} className={BUTTON} title={t('jobs.analyzeNewHint')}>
          <Sparkles className="h-3.5 w-3.5" />
          {t('jobs.analyzeNew')}
        </button>
      </PageHeader>
      {actionError ? (
        <div className="mx-4 mt-2 flex items-start gap-2 rounded-lg border border-bad/40 bg-bad-soft px-3 py-2 text-sm text-bad">
          <span className="flex-1 break-words">{actionError.text}</span>
          {actionError.toSettings ? (
            <button type="button" onClick={onOpenSettings} className="shrink-0 underline underline-offset-2 hover:text-ink">
              {t('chat.goToSettings')}
            </button>
          ) : null}
          <button type="button" onClick={() => setActionError(null)} className="p-0.5 hover:text-ink" title={t('common.close')}>
            <X className="h-4 w-4" />
          </button>
        </div>
      ) : null}
      <FilterBar filter={filter} meta={meta} onChange={update} />
      {liveError ? <div className="border-b border-bad/40 bg-bad-soft px-4 py-1.5 text-xs text-bad">{t(`jobs.queryError.${liveError}`)}</div> : null}
      {error ? (
        <div className="mx-4 mt-2 rounded-lg border border-bad/40 bg-bad-soft px-3 py-2 text-sm text-bad">{t('jobs.loadFailed', { message: error })}</div>
      ) : null}
      <div className="flex min-h-0 flex-1">
        <div className="flex min-w-0 flex-1 flex-col">
          <JobList
            items={items}
            total={total}
            loading={loading}
            loadingMore={loadingMore}
            hasMore={nextCursor !== null}
            selectedId={selectedId}
            unread={conversationUnread.unread}
            onSelect={setSelectedId}
            onRefresh={refetch}
            onLoadMore={() => void loadMore()}
          />
        </div>
        {selectedId !== null ? (
          <JobDrawer
            jobId={selectedId}
            projectId={projectId}
            jobsUpdated={jobsUpdated}
            dataRevision={stream.dataRevision}
            tailoredSaveKey={tailoredSaveKey}
            conversationSeq={stream.conversationUpdated[selectedId] ?? 0}
            interviewSeq={interviewSeqForJob(stream.interview, selectedId)}
            unreadCount={unreadCount(conversationUnread.unread, selectedId)}
            onClose={() => setSelectedId(null)}
            onViewed={markViewed}
            onConversationRead={conversationUnread.markRead}
            onNotice={onNotice}
            onProfileRef={onProfileRef}
            onDiscuss={onDiscuss}
            onOpenInterview={onOpenInterview}
            onOpenReview={onOpenReview}
            onOpenTailored={onOpenTailored}
            onWriteTicket={onWriteTicket}
            onShowTickets={onShowTickets}
            onOpenSettings={onOpenSettings}
          />
        ) : null}
      </div>
      {loginOpen ? (
        <LoginDialog
          projectId={projectId}
          loginState={loginState}
          onClose={() => setLoginOpen(false)}
          onStarted={() => {
            setLoginOpen(false);
            onNotice(t('login.started'));
          }}
        />
      ) : null}
      {configOpen && current ? (
        <CollectionConfigForm
          project={current}
          meta={meta}
          onRetryMeta={loadMeta}
          onClose={() => setConfigOpen(false)}
          onSaved={() => {
            setConfigOpen(false);
            onNotice(t('collectConfig.saved'));
            void projects.reload();
          }}
        />
      ) : null}
    </div>
  );
}

/* ---------- 筛选栏 ---------- */

interface FilterBarProps {
  filter: JobsFilter;
  meta: JobsFilterMeta | null;
  onChange: (patch: Partial<JobsFilter>) => void;
}

const LABEL = 'flex items-center gap-1.5 text-xs text-ink-3';

function FilterBar({ filter, meta, onChange }: FilterBarProps) {
  const { t } = useTranslation();
  const cities = meta?.cities ?? null;
  return (
    <div className="flex flex-wrap items-center gap-2 border-b border-border bg-panel px-4 py-2">
      <div className="relative">
        <Search className="pointer-events-none absolute top-1/2 left-2 h-3.5 w-3.5 -translate-y-1/2 text-ink-3" />
        <input
          type="search"
          value={filter.keyword}
          onChange={(e) => onChange({ keyword: e.target.value })}
          placeholder={t('jobs.filter.keywordPlaceholder')}
          className={`${INPUT} w-56 pl-7`}
          aria-label={t('jobs.filter.keyword')}
        />
      </div>
      {cities ? (
        <select value={filter.city} onChange={(e) => onChange({ city: e.target.value })} className={SELECT} aria-label={t('jobs.filter.city')}>
          <option value="">{t('jobs.filter.anyCity')}</option>
          {cities.map((city) => (
            <option key={city.code} value={city.name}>
              {city.name}
            </option>
          ))}
        </select>
      ) : (
        <input
          type="text"
          value={filter.city}
          onChange={(e) => onChange({ city: e.target.value })}
          placeholder={t('jobs.filter.cityPlaceholder')}
          className={`${INPUT} w-24`}
          aria-label={t('jobs.filter.city')}
        />
      )}
      <label className={LABEL}>
        {t('jobs.filter.salary')}
        <input
          type="text"
          inputMode="decimal"
          value={filter.salaryMin}
          onChange={(e) => onChange({ salaryMin: e.target.value })}
          placeholder={t('jobs.filter.salaryMin')}
          className={`${INPUT} w-16 text-center`}
          aria-label={t('jobs.filter.salaryMin')}
        />
        <span className="text-ink-3">–</span>
        <input
          type="text"
          inputMode="decimal"
          value={filter.salaryMax}
          onChange={(e) => onChange({ salaryMax: e.target.value })}
          placeholder={t('jobs.filter.salaryMax')}
          className={`${INPUT} w-16 text-center`}
          aria-label={t('jobs.filter.salaryMax')}
        />
        <span className="text-ink-3">K</span>
      </label>
      <select value={filter.experience} onChange={(e) => onChange({ experience: e.target.value })} className={SELECT} aria-label={t('jobs.filter.experience')}>
        <option value="">{t('jobs.filter.anyExperience')}</option>
        {EXPERIENCE_OPTIONS.map((value) => (
          <option key={value} value={value}>
            {t(`jobs.experience.${value}`, { defaultValue: value })}
          </option>
        ))}
      </select>
      <select value={filter.degree} onChange={(e) => onChange({ degree: e.target.value })} className={SELECT} aria-label={t('jobs.filter.degree')}>
        <option value="">{t('jobs.filter.anyDegree')}</option>
        {DEGREE_OPTIONS.map((value) => (
          <option key={value} value={value}>
            {t(`jobs.degree.${value}`, { defaultValue: value })}
          </option>
        ))}
      </select>
      <select value={filter.scoreMin} onChange={(e) => onChange({ scoreMin: e.target.value })} className={SELECT} aria-label={t('jobs.filter.scoreMin')}>
        <option value="">{t('jobs.filter.anyScore')}</option>
        {SCORE_MIN_OPTIONS.map((value) => (
          <option key={value} value={value}>
            {t('jobs.scoreAtLeast', { n: value })}
          </option>
        ))}
      </select>
      <select
        value={filter.liveStatus}
        onChange={(e) => onChange({ liveStatus: e.target.value as JobsFilter['liveStatus'] })}
        className={SELECT}
        aria-label={t('jobs.filter.liveStatus')}
      >
        <option value="">{t('jobs.filter.anyLive')}</option>
        {LIVE_STATUS_OPTIONS.map((value) => (
          <option key={value} value={value}>
            {t(`jobs.live.${value}`)}
          </option>
        ))}
      </select>
      <label className="flex items-center gap-1.5 text-sm text-ink-2">
        <input type="checkbox" checked={filter.onlyNew} onChange={(e) => onChange({ onlyNew: e.target.checked })} className="accent-accent" />
        {t('jobs.filter.onlyNew')}
      </label>
      <label className="flex items-center gap-1.5 text-sm text-ink-2">
        <input type="checkbox" checked={filter.candidatesOnly} onChange={(e) => onChange({ candidatesOnly: e.target.checked })} className="accent-accent" />
        {t('jobs.filter.candidatesOnly')}
      </label>
      <select value={filter.sort} onChange={(e) => onChange({ sort: e.target.value as JobsFilter['sort'] })} className={SELECT} aria-label={t('jobs.filter.sort')}>
        {SORT_OPTIONS.map((value) => (
          <option key={value} value={value}>
            {t(`jobs.sort.${value}`)}
          </option>
        ))}
      </select>
      {isDefaultFilter(filter) ? null : (
        <button type="button" onClick={() => onChange({ ...DEFAULT_FILTER })} className={BUTTON}>
          <RotateCcw className="h-3.5 w-3.5" />
          {t('jobs.filter.reset')}
        </button>
      )}
    </div>
  );
}

/* ---------- 列表 ---------- */

interface JobListProps {
  items: JobCard[];
  total: number;
  loading: boolean;
  loadingMore: boolean;
  hasMore: boolean;
  selectedId: number | null;
  /** 岗位 id → HR 未读条数（M6，PRD F-06）。 */
  unread: UnreadMap;
  onSelect: (id: number) => void;
  onRefresh: () => void;
  onLoadMore: () => void;
}

function JobList({ items, total, loading, loadingMore, hasMore, selectedId, unread, onSelect, onRefresh, onLoadMore }: JobListProps) {
  const { t } = useTranslation();

  if (!loading && items.length === 0) {
    return (
      <div className="flex flex-1 flex-col items-center justify-center gap-2 px-6 text-center text-sm text-ink-3">
        <div>{t('jobs.empty')}</div>
        <div className="text-xs">{t('jobs.emptyHint')}</div>
        <button type="button" onClick={onRefresh} className={`${BUTTON} mt-2`}>
          <RefreshCw className="h-3.5 w-3.5" />
          {t('common.refresh')}
        </button>
      </div>
    );
  }

  return (
    <div className="min-h-0 flex-1 overflow-auto">
      <table className="w-full min-w-[960px] border-collapse text-sm">
        <thead className="sticky top-0 z-10 bg-panel text-xs text-ink-3">
          <tr className="border-b border-border text-left">
            <th className="px-4 py-2 font-medium">{t('jobs.col.title')}</th>
            <th className="px-4 py-2 font-medium">{t('jobs.col.company')}</th>
            <th className="px-4 py-2 font-medium">{t('jobs.col.salary')}</th>
            <th className="px-4 py-2 font-medium">{t('jobs.col.location')}</th>
            <th className="px-4 py-2 font-medium">{t('jobs.col.requirement')}</th>
            <th className="px-4 py-2 font-medium">{t('jobs.col.score')}</th>
            <th className="px-4 py-2 font-medium">{t('jobs.col.firstSeen')}</th>
          </tr>
        </thead>
        <tbody>
          {loading && items.length === 0 ? (
            <tr>
              <td colSpan={7} className="px-4 py-10 text-center text-ink-3">
                <LoaderCircle className="mx-auto h-5 w-5 animate-spin" />
              </td>
            </tr>
          ) : null}
          {items.map((job) => {
            const brand = brandText(job.brand);
            const unreadHere = unreadCount(unread, job.id);
            return (
              <tr
                key={job.id}
                onClick={() => onSelect(job.id)}
                className={`cursor-pointer border-b border-border hover:bg-hover ${selectedId === job.id ? 'bg-accent-soft/40' : ''}`}
              >
                <td className="max-w-[360px] px-4 py-2.5 align-top">
                  <div className="flex items-center gap-1.5">
                    {job.is_new ? <span className="h-1.5 w-1.5 shrink-0 rounded-full bg-accent" title={t('jobs.new')} /> : null}
                    <span className="truncate font-medium text-ink">{job.title}</span>
                    {unreadHere > 0 ? (
                      <span className={`${UNREAD_CHIP} shrink-0`} title={t('jobs.unreadHint')}>
                        {t('jobs.unreadBadge', { n: unreadHere })}
                      </span>
                    ) : null}
                    {job.live_status === 'closed' ? <span className={`${CHIP} shrink-0`}>{t('jobs.live.closed')}</span> : null}
                  </div>
                  {job.skills.length ? (
                    <div className="mt-1 flex flex-wrap gap-1">
                      {job.skills.slice(0, 5).map((skill) => (
                        <span key={skill} className={CHIP}>
                          {skill}
                        </span>
                      ))}
                    </div>
                  ) : null}
                </td>
                <td className="px-4 py-2.5 align-top">
                  <div className="text-ink">{job.company}</div>
                  {brand ? <div className="max-w-[200px] truncate text-xs text-ink-3">{brand}</div> : null}
                </td>
                <td className="whitespace-nowrap px-4 py-2.5 align-top font-medium text-accent">{job.salary_text || '—'}</td>
                <td className="whitespace-nowrap px-4 py-2.5 align-top text-ink-2">{locationText(job) || '—'}</td>
                <td className="whitespace-nowrap px-4 py-2.5 align-top text-ink-2">{[job.experience, job.degree].filter(Boolean).join(' · ') || '—'}</td>
                <td className="whitespace-nowrap px-4 py-2.5 align-top">
                  {job.coarse_score === null ? (
                    <span className="text-ink-3">{t('jobs.unscored')}</span>
                  ) : (
                    <span className={`rounded-full px-2 py-0.5 text-xs font-medium ${scoreTone(job.fit_level)}`}>
                      {formatScore(job.coarse_score)}
                      {job.fit_level ? ` · ${t(`jobs.fit.${job.fit_level}`, { defaultValue: job.fit_level })}` : ''}
                    </span>
                  )}
                </td>
                <td className="whitespace-nowrap px-4 py-2.5 align-top text-xs text-ink-3">{formatTime(job.first_seen_at)}</td>
              </tr>
            );
          })}
        </tbody>
      </table>
      <div className="flex items-center justify-center gap-3 border-t border-border py-2 text-xs text-ink-3">
        <span>{t('jobs.loaded', { loaded: items.length, total })}</span>
        {hasMore ? (
          <button type="button" onClick={onLoadMore} disabled={loadingMore} className={BUTTON}>
            {loadingMore ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : null}
            {loadingMore ? t('common.loading') : t('jobs.loadMore')}
          </button>
        ) : (
          <span>{t('jobs.noMore')}</span>
        )}
      </div>
    </div>
  );
}
