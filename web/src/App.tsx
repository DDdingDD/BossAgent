// 应用外壳：侧栏（品牌 / 导航 / 方向切换 / 会话列表 / 日志入口）+ 页面区域 + 任务面板 + 全局提示。
// 数据钩子在此提升：方向决定 Agent WS 绑定（?project_id=），设置决定主题与语言；
// 任务流 `/ws/tasks` 是全局通道，切方向不重连（AC-02-10）。
// 页面间交接状态也在此提升（每次只挂载当前页面）：岗位页「分析新增」→ 对话输入框草稿；
// 对话 / 岗位抽屉点击 `[P-n]` → 档案页定位项；档案重评结果的全局提示；
// M3：Agent 保存建议草案 / 工具卡片「去审阅」→ 简历页「建议审阅」选中岗位；档案卡片「查看来源消息」→ 切会话并定位工具卡片；
// 岗位抽屉 → 固定到对话的岗位（F-04-08，每条消息末尾追加引用行）；定制简历编辑器 ↔ 岗位抽屉 / 建议审阅双向入口。
// M4：界面发起的平台写票据（抽屉 / 卡片「编辑并重新预览」出票时登记，对话页批准后由界面直接执行，ADR-015）与执行结论横幅。
// M5：面试页定位目标（岗位抽屉「模拟面试记录」/ 对话页面试横幅「查看报告」→ 面试页选中那场）；
// 面试页「重新面试」/「转入简历建议」→ 对话页（固定岗位），报告证据 `[P-n]` → 档案页定位，「回到岗位」→ 岗位抽屉。
// M6：面试恢复（F-08-07）——对话页恢复横幅 / 面试页「回到面试」→ 切回面试绑定的 Pi 会话并回到对话页；
// 首启引导清单（PRD §2.4 场景 0）——对话页清单「上传简历」→ 简历页「档案」标签。

import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Briefcase, CalendarDays, FileText, FolderOpen, MessageSquare, Settings as SettingsIcon, X } from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import { api, errorMessage } from './api';
import { pendingConfirmationCount } from './chat/confirmationPreview';
import type { PinnedJob } from './chat/pinned';
import { PlatformWriteBanners } from './components/PlatformWriteBanners';
import { ProjectSwitcher } from './components/ProjectSwitcher';
import { SessionList } from './components/SessionList';
import { TaskPanel } from './components/TaskPanel';
import { useAgentStream } from './hooks/useAgentStream';
import type { JobsUpdated } from './hooks/useAgentStream';
import { useProjects } from './hooks/useProjects';
import { useSettings } from './hooks/useSettings';
import { useTaskStream } from './hooks/useTaskStream';
import type { UiWriteArgs } from './messaging/write';
import { sessionForInterview } from './interviews/resume';
import { Chat } from './pages/Chat';
import { Interviews } from './pages/Interviews';
import { Jobs } from './pages/Jobs';
import { Resume, type ResumeTab } from './pages/Resume';
import { SettingsPage } from './pages/Settings';
import { RESUME_MATCH_PROMPT, autoSendBlocker, dispositionAccepted, type PendingParse } from './profile/autoParse';
import { savedSuggestionFromRun, type ConversationSource, type SavedSuggestion } from './resumes/suggestions';
import { savedTailoredFromRun } from './resumes/tailored';
import type { InterviewSummary, JobBrief, ResumeView, WriteOutcome } from './types';

type Page = 'chat' | 'settings' | 'jobs' | 'resume' | 'interviews';

const NAV: { key: Page; icon: LucideIcon }[] = [
  { key: 'chat', icon: MessageSquare },
  { key: 'settings', icon: SettingsIcon },
  { key: 'jobs', icon: Briefcase },
  { key: 'resume', icon: FileText },
  { key: 'interviews', icon: CalendarDays },
];

interface Notice {
  id: number;
  text: string;
}

export function App() {
  const { t } = useTranslation();
  const [page, setPage] = useState<Page>('chat');
  const [notice, setNotice] = useState<Notice | null>(null);
  const projects = useProjects();
  const settings = useSettings();
  const stream = useAgentStream(projects.projectId);
  const tasks = useTaskStream(projects.projectId);
  // 简历上传后的自动解析（F-03-02）：待解析状态放在 App 级，切页不丢；Pi 就绪后自动发送一次，
  // 未受理 / 失败则保留，由档案页「开始解析」兜底
  const [pendingParse, setPendingParse] = useState<PendingParse | null>(null);
  const [parseSending, setParseSending] = useState(false);
  const autoAttemptRef = useRef<number | null>(null);

  const onNotice = useCallback((text: string) => setNotice({ id: Date.now(), text }), []);

  const status = stream.snapshot?.status ?? 'idle';

  const sendParse = useCallback(async () => {
    if (!pendingParse || parseSending) return;
    if (autoSendBlocker(pendingParse, { projectId: projects.projectId, status: stream.snapshot?.status ?? null, connection: stream.connection }) !== 'none') return;
    setParseSending(true);
    try {
      const { disposition } = await api.agent.prompt(RESUME_MATCH_PROMPT);
      if (dispositionAccepted(disposition)) {
        setPendingParse(null);
        onNotice(t('resume.parse.sent', { version: pendingParse.version }));
      } else {
        onNotice(t('resume.parse.unaccepted', { disposition, version: pendingParse.version }));
      }
    } catch (e) {
      onNotice(t('resume.parse.failed', { message: errorMessage(e) }));
    } finally {
      setParseSending(false);
    }
  }, [pendingParse, parseSending, projects.projectId, stream.snapshot?.status, stream.connection, onNotice, t]);

  // 自动发送只尝试一次（失败后不重试，避免网络异常时循环请求）
  const parseBlocker = autoSendBlocker(pendingParse, { projectId: projects.projectId, status: stream.snapshot?.status ?? null, connection: stream.connection });
  useEffect(() => {
    if (parseBlocker !== 'none' || parseSending || !pendingParse || autoAttemptRef.current === pendingParse.resumeId) return;
    autoAttemptRef.current = pendingParse.resumeId;
    void sendParse();
  }, [parseBlocker, parseSending, pendingParse, sendParse]);

  const requestParse = useCallback(
    (resume: ResumeView) => {
      if (projects.projectId === null) return;
      setPendingParse({ projectId: projects.projectId, resumeId: resume.id, version: resume.version });
    },
    [projects.projectId],
  );

  // 岗位页「分析新增」预填到对话输入框的消息：ChatInput 挂载后取走即清空
  const [draft, setDraft] = useState<string | null>(null);
  const openChatWith = useCallback((text: string) => {
    setPage('chat');
    setDraft(text);
  }, []);
  const onDraftConsumed = useCallback(() => setDraft(null), []);

  // 对话消息 / 岗位抽屉 / 建议卡片里点击 `[P-n]`：切到档案页「档案」标签定位该项（档案页取到后即清空）
  const [resumeTab, setResumeTab] = useState<ResumeTab>('profile');
  const [focusItemId, setFocusItemId] = useState<number | null>(null);
  const focusProfileItemId = useCallback((id: number) => {
    setFocusItemId(id);
    setResumeTab('profile');
    setPage('resume');
  }, []);
  const onFocusHandled = useCallback(() => setFocusItemId(null), []);
  // 首启引导清单（M6，PRD §2.4 场景 0）：「上传简历」→ 简历页「档案」标签（上传入口在那里）
  const openProfile = useCallback(() => {
    setResumeTab('profile');
    setPage('resume');
  }, []);

  // 建议审阅的选中岗位（M3）：工具卡片「去审阅」、Agent 保存草案成功、定制简历编辑器「查看建议」→ 切到「建议审阅」；审阅页取到后即清空
  const [reviewJobId, setReviewJobId] = useState<number | null>(null);
  const onReviewHandled = useCallback(() => setReviewJobId(null), []);
  const openReviewByJob = useCallback((jobId: number) => {
    setResumeTab('review');
    setReviewJobId(jobId);
    setPage('resume');
  }, []);
  const openReview = useCallback((target: SavedSuggestion) => openReviewByJob(target.jobId), [openReviewByJob]);

  // 定制简历的选中目标（M3）：抽屉「定制简历」小节、工具卡片「打开」、Agent 保存成功 → 切到「定制简历」；编辑器取到后即清空
  const [tailoredResumeId, setTailoredResumeId] = useState<number | null>(null);
  const onTailoredHandled = useCallback(() => setTailoredResumeId(null), []);
  const openTailored = useCallback((resumeId: number) => {
    setResumeTab('tailored');
    setTailoredResumeId(resumeId);
    setPage('resume');
  }, []);

  // 固定到对话的岗位（F-04-08）：抽屉「与 Agent 讨论」/「生成定制简历」/「模拟面试」、面试页「重新面试」/「转入简历建议」→ 切到对话页；切方向即取消
  const [pinnedJob, setPinnedJob] = useState<PinnedJob | null>(null);
  const onUnpin = useCallback(() => setPinnedJob(null), []);
  const pinJob = useCallback((job: JobBrief, draft?: string) => {
    setPinnedJob(job);
    setPage('chat');
    if (draft !== undefined) setDraft(draft);
  }, []);

  // 面试页定位目标（M5）：抽屉「模拟面试记录」/ 对话页横幅「查看报告」→ 切到面试页并选中那场；面试页取到后即清空
  const [interviewsFocusId, setInterviewsFocusId] = useState<number | null>(null);
  const onInterviewFocusHandled = useCallback(() => setInterviewsFocusId(null), []);
  const openInterview = useCallback((interviewId: number) => {
    setInterviewsFocusId(interviewId);
    setPage('interviews');
  }, []);

  // 面试恢复（M6，F-08-07）：切回这场面试绑定的 Pi 会话再回到对话页。切到面试自己的会话不会中止它（服务端只中止
  // 绑定在「当前」会话上的面试）；绑定的会话已不在索引里 / 切换失败时提示并返回 false，放弃仍由用户在原处决定
  const resumeInterview = useCallback(
    async (interview: InterviewSummary) => {
      try {
        const target = sessionForInterview(await api.sessions.list(), interview);
        if (!target) {
          onNotice(t('interviews.resume.sessionMissing'));
          return false;
        }
        if (!target.is_current) await api.sessions.switch(target.id);
        setPage('chat');
        return true;
      } catch (e) {
        onNotice(t('interviews.resume.failed', { message: errorMessage(e) }));
        return false;
      }
    },
    [onNotice, t],
  );

  // 岗位页选中的岗位提升到 App：定制简历编辑器「回到岗位」要能从别的页面打开该岗位的抽屉
  const [selectedJobId, setSelectedJobId] = useState<number | null>(null);
  const backToJob = useCallback((jobId: number) => {
    setSelectedJobId(jobId);
    setPage('jobs');
  }, []);

  // 界面发起的平台写票据（M4，ADR-015）：origin 由服务端票据决定；这里只缓存 REST 预览的执行参数，
  // 刷新 / 重连后由水合票据的 preview 补回。最近一次界面执行的结论在顶部横幅显示到用户关闭或换方向
  const [uiWriteTickets, setUiWriteTickets] = useState<Record<string, UiWriteArgs>>({});
  const registerUiWrite = useCallback((ticketId: string, args: UiWriteArgs) => setUiWriteTickets((prev) => ({ ...prev, [ticketId]: args })), []);
  const [writeOutcome, setWriteOutcome] = useState<WriteOutcome | null>(null);
  const showTickets = useCallback(() => setPage('chat'), []);
  // 「在浏览器中查看」（M4b）：把当前方向专属 Chrome 的聊天页标签带到前台；失败在触发它的卡片 / 横幅上提示
  const focusBrowser = useCallback(async () => {
    await api.browser.focus(projects.projectId ?? undefined);
  }, [projects.projectId]);
  // 票据终结（consumed / rejected / expired）后不再需要执行参数
  const confirmations = stream.confirmations;
  useEffect(() => {
    setUiWriteTickets((prev) => {
      const next = Object.fromEntries(Object.entries(prev).filter(([id]) => {
        const status = confirmations[id]?.status;
        return status === undefined || status === 'pending' || status === 'approved';
      }));
      return Object.keys(next).length === Object.keys(prev).length ? prev : next;
    });
  }, [confirmations]);

  // 侧栏「对话」徽标（M6）：仍待确认的票据数。过期由 expires_at 派生、不一定伴随新事件，所以有待确认票据时定时重算
  const [confirmNow, setConfirmNow] = useState(() => Date.now());
  useEffect(() => {
    if (!Object.values(confirmations).some((ticket) => ticket.status === 'pending')) return undefined;
    const timer = window.setInterval(() => setConfirmNow(Date.now()), 30_000);
    return () => window.clearInterval(timer);
  }, [confirmations]);
  const pendingConfirmations = pendingConfirmationCount(Object.values(confirmations), confirmNow);

  // Agent 保存建议草案 / 定制简历：只跟踪实时看到的运行（历史消息重放出来的不算）。
  // 在聊天页 → 直接切到对应标签；在其他页 → 只提示，由工具卡片进入
  const toolRuns = stream.toolRuns;
  const liveRunsRef = useRef(new Set<string>());
  useEffect(() => {
    for (const [toolCallId, run] of Object.entries(toolRuns)) {
      if (run.status === 'running') {
        liveRunsRef.current.add(toolCallId);
        continue;
      }
      if (!liveRunsRef.current.delete(toolCallId)) continue;
      const savedSuggestion = savedSuggestionFromRun(run);
      if (savedSuggestion) {
        if (page === 'chat') {
          openReview(savedSuggestion);
        } else {
          onNotice(t('resume.review.savedNotice', { job: savedSuggestion.job ? `${savedSuggestion.job.title} · ${savedSuggestion.job.company}` : `#${savedSuggestion.jobId}` }));
        }
        continue;
      }
      const savedTailored = savedTailoredFromRun(run);
      if (savedTailored) {
        if (page === 'chat') {
          openTailored(savedTailored.resumeId);
        } else {
          onNotice(t('resume.tailored.savedNotice', { job: savedTailored.job ? `${savedTailored.job.title} · ${savedTailored.job.company}` : `#${savedTailored.jobId}`, name: savedTailored.fileName }));
        }
      }
    }
  }, [toolRuns, page, openReview, openTailored, onNotice, t]);

  // 对话来源档案项的「查看来源消息」：先切到保存该建议的会话，再由对话页滚动并高亮对应工具卡片
  const [sourceJump, setSourceJump] = useState<ConversationSource | null>(null);
  const onSourceHandled = useCallback(() => setSourceJump(null), []);
  const showSourceMessage = useCallback(
    async (source: ConversationSource) => {
      try {
        const sessions = await api.sessions.list();
        const target = sessions.find((item) => item.pi_session_id === source.sessionId) ?? null;
        if (!target) {
          onNotice(t('chat.sourceMissing'));
          return;
        }
        if (!target.is_current) await api.sessions.switch(target.id);
        setSourceJump(source);
        setPage('chat');
      } catch (e) {
        onNotice(t('resume.actions.failed', { message: errorMessage(e) }));
      }
    },
    [onNotice, t],
  );
  // 会话切换后消息列表里找不到该工具调用（8 秒内没有定位到）→ 撤回定位并提示
  useEffect(() => {
    if (!sourceJump) return undefined;
    const timer = window.setTimeout(() => {
      setSourceJump(null);
      onNotice(t('chat.sourceMissing'));
    }, 8000);
    return () => window.clearTimeout(timer);
  }, [sourceJump, onNotice, t]);

  // 换方向：固定岗位 / 选中的岗位 / 审阅与编辑目标 / 来源消息定位 / 平台写票据与结论 / 面试页定位都只对旧方向有意义
  useEffect(() => {
    setPinnedJob(null);
    setSelectedJobId(null);
    setReviewJobId(null);
    setTailoredResumeId(null);
    setSourceJump(null);
    setUiWriteTickets({});
    setWriteOutcome(null);
    setInterviewsFocusId(null);
  }, [projects.projectId]);

  // 档案确认 / 拒绝后的全库重评（ADR-013）：结果与当前页面无关，全局提示一次（岗位页另有顶栏常驻提示）
  const jobsUpdated = stream.jobsUpdated;
  const noticedRescoreRef = useRef<JobsUpdated | null>(null);
  useEffect(() => {
    if (!jobsUpdated || jobsUpdated.reason !== 'rescore' || jobsUpdated === noticedRescoreRef.current) return;
    noticedRescoreRef.current = jobsUpdated;
    onNotice(t('jobs.rescored', { n: jobsUpdated.updated }));
  }, [jobsUpdated, onNotice, t]);

  // 全局提示 4 秒后自动消失
  useEffect(() => {
    if (!notice) return undefined;
    const timer = window.setTimeout(() => setNotice(null), 4000);
    return () => window.clearTimeout(timer);
  }, [notice]);

  const openLogs = () => {
    window.bossagentDesktop?.openPath('logs').catch((e) => setNotice({ id: Date.now(), text: String(e) }));
  };

  const sessionKey = stream.snapshot?.session?.id ?? null;

  // 快照携带的 project_id 与本地方向不一致（别处创建 / 切换了方向）→ 重新拉取方向列表
  const snapshotProjectId = stream.snapshot?.project_id ?? null;
  useEffect(() => {
    if (snapshotProjectId !== null && snapshotProjectId !== projects.projectId) void projects.reload();
  }, [snapshotProjectId, projects.projectId, projects.reload]);

  return (
    <div className="flex h-screen w-screen overflow-hidden bg-canvas text-ink">
      <aside className="flex w-60 shrink-0 flex-col border-r border-border bg-panel">
        <div className="app-drag flex h-10 shrink-0 items-center px-4">
          <span className="text-sm font-semibold tracking-wide text-ink">{t('app.name')}</span>
        </div>
        <nav className="px-2 pb-1">
          {NAV.map(({ key, icon: Icon }) => (
            <button
              key={key}
              type="button"
              onClick={() => setPage(key)}
              className={`mb-0.5 flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm ${page === key ? 'bg-accent-soft text-accent' : 'text-ink-2 hover:bg-hover hover:text-ink'}`}
            >
              <Icon className="h-4 w-4 shrink-0" />
              {t(`app.nav.${key}`)}
              {key === 'chat' && page !== 'chat' && pendingConfirmations > 0 ? (
                <span
                  className="ml-auto rounded-full bg-warn px-1.5 py-0.5 text-xs font-semibold leading-none text-white"
                  title={t('chat.card.pendingCount', { n: pendingConfirmations })}
                >
                  {pendingConfirmations}
                </span>
              ) : null}
            </button>
          ))}
        </nav>
        <ProjectSwitcher projects={projects} status={status} />
        <SessionList
          projectId={projects.projectId}
          sessionKey={sessionKey}
          messageCount={stream.messages.length}
          ready={status === 'ready'}
          onError={onNotice}
        />
        <div className="border-t border-border p-2">
          <button type="button" onClick={openLogs} className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-ink-3 hover:bg-hover hover:text-ink">
            <FolderOpen className="h-3.5 w-3.5" />
            {t('app.openLogs')}
          </button>
        </div>
      </aside>

      <main className="flex min-w-0 flex-1 flex-col">
        {projects.error ? (
          <div className="mx-6 mt-3 flex items-start gap-2 rounded-lg border border-bad/40 bg-bad-soft px-4 py-2 text-sm text-bad">
            <span className="flex-1 break-words">{projects.error}</span>
            <button type="button" onClick={() => projects.setError(null)} className="p-0.5 hover:text-ink" title={t('common.close')}>
              <X className="h-4 w-4" />
            </button>
          </div>
        ) : null}
        <PlatformWriteBanners
          tasks={tasks}
          outcome={writeOutcome}
          onDismissOutcome={() => setWriteOutcome(null)}
          onOpenSettings={() => setPage('settings')}
          onFocusBrowser={focusBrowser}
        />
        <div className="min-h-0 flex-1">
          {page === 'chat' ? (
            <Chat
              stream={stream}
              projects={projects}
              onOpenSettings={() => setPage('settings')}
              onNotice={onNotice}
              draft={draft}
              onDraftConsumed={onDraftConsumed}
              onProfileRef={focusProfileItemId}
              onOpenReview={openReview}
              onOpenTailored={openTailored}
              pinnedJob={pinnedJob}
              onUnpin={onUnpin}
              focusToolCallId={sourceJump?.toolCallId ?? null}
              onFocusHandled={onSourceHandled}
              uiWriteTickets={uiWriteTickets}
              onRegisterUiWrite={registerUiWrite}
              onWriteOutcome={setWriteOutcome}
              onFocusBrowser={focusBrowser}
              onOpenInterview={openInterview}
              onOpenJob={backToJob}
              onResumeInterview={resumeInterview}
              tasks={tasks}
              onOpenProfile={openProfile}
            />
          ) : null}
          {page === 'settings' ? <SettingsPage stream={stream} settings={settings} projects={projects.projects} projectId={projects.projectId} tasks={tasks} onNotice={onNotice} /> : null}
          {page === 'jobs' ? (
            <Jobs
              projects={projects}
              stream={stream}
              tasks={tasks}
              onNotice={onNotice}
              onOpenSettings={() => setPage('settings')}
              onOpenChat={openChatWith}
              onProfileRef={focusProfileItemId}
              selectedJobId={selectedJobId}
              onSelect={setSelectedJobId}
              onDiscuss={(job, draftText) => pinJob(job, draftText)}
              onOpenInterview={openInterview}
              onOpenReview={openReviewByJob}
              onOpenTailored={openTailored}
              onWriteTicket={registerUiWrite}
              onShowTickets={showTickets}
            />
          ) : null}
          {page === 'resume' ? (
            <Resume
              projects={projects}
              stream={stream}
              tab={resumeTab}
              onTabChange={setResumeTab}
              onNotice={onNotice}
              pendingParse={pendingParse}
              parseSending={parseSending}
              onParseRequested={requestParse}
              onParseNow={() => void sendParse()}
              focusItemId={focusItemId}
              onFocusHandled={onFocusHandled}
              reviewJobId={reviewJobId}
              onReviewHandled={onReviewHandled}
              tailoredResumeId={tailoredResumeId}
              onTailoredHandled={onTailoredHandled}
              onBackToJob={backToJob}
              onOpenReview={openReviewByJob}
              onShowSourceMessage={(source) => void showSourceMessage(source)}
              onProfileRef={focusProfileItemId}
            />
          ) : null}
          {page === 'interviews' ? (
            <Interviews
              projects={projects}
              stream={stream}
              onNotice={onNotice}
              focusId={interviewsFocusId}
              onFocusHandled={onInterviewFocusHandled}
              onDiscuss={pinJob}
              onProfileRef={focusProfileItemId}
              onBackToJob={backToJob}
              onResumeInterview={resumeInterview}
            />
          ) : null}
        </div>
        <TaskPanel stream={tasks} projectId={projects.projectId} />
      </main>

      {notice ? (
        <div className="pointer-events-none absolute bottom-6 left-1/2 z-30 -translate-x-1/2 rounded-lg border border-border bg-raised px-4 py-2 text-sm text-ink shadow-lg">
          {notice.text}
        </div>
      ) : null}
    </div>
  );
}
