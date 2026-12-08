// 对话页（F-04-01…08）：消息列表 · 确认卡片 · 输入框；NoModel 门控与崩溃提示。
// 固定岗位（F-04-08）：输入框上方的固定条；发送时在消息末尾追加岗位引用行并传 pinned_job_id（chat/pinned.ts），
// 服务端校验岗位属于 Agent 当前方向，404 时提示并取消固定。
// 平台写票据（M4，ADR-015）：界面发起的（岗位抽屉 / 卡片「编辑并重新预览」）批准后由界面直接 execute 并重传同一参数，
// 结论交给顶部横幅；Agent 发起的批准后仍是通知 Agent 重放。卡片上的「编辑并重新预览」= 用新文本再走 REST 预览；
// 「在浏览器中查看」（M4b）= `POST /api/browser/focus`，处理函数由 App 提供（顶部横幅共用）。
// 面试横幅（M5，PRD §3.8）：当前会话有进行中的面试时显示进度与快捷动作（提示 / 下一题 / 跳过 / 结束面试 / 放弃），
// 完成后可跳到面试页看报告；创建 / 提交报告仍只走对话里的确认卡片。
// 面试恢复（M6，F-08-07）：进行中的面试绑定在别的 Pi 会话上时，在面试横幅之上显示「回到面试」（interviews/ResumeBanner.tsx）。
// 自动重试（M6，ARCH §16）：Pi 自动重试留下的连续错误消息在渲染时折叠（chat/retryFolding.ts）；重试结束后末尾仍是错误时，
// 在这里显示归类后的失败横幅（chat/connectionBanner.ts）——「重新发送上一条」重放原消息及原岗位绑定，不改用当前固定岗位。
// 首启引导（M6，PRD §2.4 场景 0）：必做步骤（选择模型 → 登录 BOSS → 上传简历）没做完时，顶部显示引导清单（onboarding/）；
// 清单可见且「选择模型」未完成时由清单代替 NoModel 横幅，其余情况横幅照常。

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { AlertTriangle, Pin, RefreshCw, X } from 'lucide-react';
import { api, errorMessage } from '../api';
import { confirmAndAbortStreaming } from '../agentGuard';
import { readyFailureReason, waitForReady, type ReadyWaitFailure, type TranslateFn } from '../agent/ready';
import { deriveFailure, FAILURE_HINT, FAILURE_TITLE, resendablePrompt, type ResendablePrompt } from '../chat/connectionBanner';
import { isPinnedRejected, jobLabel, withPinnedLine, type PinnedJob } from '../chat/pinned';
import { foldRetries } from '../chat/retryFolding';
import { useInterview } from '../hooks/useInterview';
import type { useAgentStream } from '../hooks/useAgentStream';
import type { useProjects } from '../hooks/useProjects';
import type { useTaskStream } from '../hooks/useTaskStream';
import { InterviewBanner } from '../interviews/InterviewBanner';
import { ResumeBanner } from '../interviews/ResumeBanner';
import { isPlatformWriteAction, ticketChannel, ticketOrigin, uiWriteArgsFromPreview, uiWriteArgsFromTicket, writeErrorText, writeExecuteBody, writePathAction, type UiWriteArgs } from '../messaging/write';
import { OnboardingChecklist } from '../onboarding/OnboardingChecklist';
import { useOnboarding } from '../onboarding/useOnboarding';
import type { SavedSuggestion } from '../resumes/suggestions';
import type { InterviewSummary, Ticket, WriteOutcome } from '../types';
import { ChatInput } from '../components/ChatInput';
import { ConfirmationCard } from '../components/ConfirmationCard';
import { MessageList } from '../components/MessageList';
import { ConnectionIndicator, StatusBadge } from '../components/StatusBadge';

interface ChatProps {
  stream: ReturnType<typeof useAgentStream>;
  projects: ReturnType<typeof useProjects>;
  onOpenSettings: () => void;
  onNotice: (message: string) => void;
  /** 其他页面预填到输入框的消息（只预填，不自动发送）。 */
  draft: string | null;
  onDraftConsumed: () => void;
  /** 点击助手消息里的 `[P-n]` 引用：切到档案页定位。 */
  onProfileRef: (id: number) => void;
  /** 工具卡片「去审阅」：切到「简历 → 建议审阅」并选中该岗位。 */
  onOpenReview: (target: SavedSuggestion) => void;
  /** 工具卡片「打开定制简历」：切到「简历 → 定制简历」并选中该份。 */
  onOpenTailored: (resumeId: number) => void;
  /** 固定到对话的岗位（F-04-08）；null = 未固定。 */
  pinnedJob: PinnedJob | null;
  onUnpin: () => void;
  /** 档案卡片「查看来源消息」：滚动并高亮这张工具卡片；处理完回调清掉。 */
  focusToolCallId: string | null;
  onFocusHandled: () => void;
  /** 界面发起的平台写票据（M4）：票据 id → 执行参数；批准后由界面直接执行。 */
  uiWriteTickets: Record<string, UiWriteArgs>;
  onRegisterUiWrite: (ticketId: string, args: UiWriteArgs) => void;
  /** 界面执行的平台写结论 → 顶部横幅。 */
  onWriteOutcome: (outcome: WriteOutcome) => void;
  /** 「在浏览器中查看」：把当前方向专属 Chrome 的聊天页标签带到前台（服务端判浏览器忙 / 登录态）。 */
  onFocusBrowser: () => Promise<void>;
  /** 面试横幅「查看报告」（M5）：切到面试页并定位这场。 */
  onOpenInterview: (interviewId: number) => void;
  /** 确认卡片上的岗位（M6）：切到岗位页并打开它的抽屉。 */
  onOpenJob: (jobId: number) => void;
  /** 面试恢复（M6，F-08-07）：切回这场面试绑定的 Pi 会话（已不存在 / 切换失败时由 App 提示，返回 false）。 */
  onResumeInterview: (interview: InterviewSummary) => Promise<boolean>;
  /** 任务流（全局通道，M6）：首启引导清单用其中的实时登录态。 */
  tasks: ReturnType<typeof useTaskStream>;
  /** 首启引导清单「上传简历」（M6）：切到「简历 → 档案」标签（上传入口在那里）。 */
  onOpenProfile: () => void;
}

export function Chat({
  stream,
  projects,
  onOpenSettings,
  onNotice,
  draft,
  onDraftConsumed,
  onProfileRef,
  onOpenReview,
  onOpenTailored,
  pinnedJob,
  onUnpin,
  focusToolCallId,
  onFocusHandled,
  uiWriteTickets,
  onRegisterUiWrite,
  onWriteOutcome,
  onFocusBrowser,
  onOpenInterview,
  onOpenJob,
  onResumeInterview,
  tasks,
  onOpenProfile,
}: ChatProps) {
  const { t } = useTranslation();
  const { snapshot, messages, retry, pendingMessage, toolRuns, confirmations, connection } = stream;
  const status = snapshot?.status ?? 'idle';
  const ready = status === 'ready';
  const canSend = ready && connection === 'open';
  const [error, setError] = useState<string | null>(null);
  const [commands, setCommands] = useState<{ name: string; description: string }[]>([]);
  const [busyTicket, setBusyTicket] = useState<string | null>(null);
  const [restarting, setRestarting] = useState(false);
  /** 用户已关闭的失败横幅（按「消息数 + 错误原文」识别；同一轮失败重发后再次出现会重新提示）。 */
  const [dismissedFailure, setDismissedFailure] = useState<string | null>(null);
  // 当前会话的面试横幅与「绑定在别的会话上」的恢复横幅共用同一份水合（切会话即重新水合）
  const interview = useInterview(stream, projects.projectId);
  // 首启引导清单：必做步骤没做完时显示；可见且「选择模型」未完成时由它代替 NoModel 横幅
  const onboarding = useOnboarding(stream, projects.projectId, tasks.loginState);
  const modelTodo = onboarding.steps.some((item) => item.id === 'model' && item.state === 'todo');

  /** 自动重试折叠只在渲染时做：实时流与重载得到同一结果，`stream.messages` 保持原始。 */
  const items = useMemo(() => foldRetries(messages), [messages]);
  const failure = deriveFailure(items, retry, status);
  const failureKey = failure ? `${items.length}:${failure.message}` : null;
  const resendable = failure ? resendablePrompt(items) : null;

  useEffect(() => {
    if (!ready) return;
    api.agent
      .commands()
      .then(setCommands)
      .catch(() => setCommands([]));
  }, [ready, snapshot?.session?.id]);

  useEffect(() => {
    if (!stream.resyncNotice) return;
    onNotice(t(`chat.${stream.resyncNotice}`));
    stream.clearNotice();
  }, [stream.resyncNotice, onNotice, stream.clearNotice, t]);

  // 确认票据被消费（工具真正执行）后刷新方向列表——create_project 可能新增了方向
  const consumedRef = useRef(new Set<string>());
  useEffect(() => {
    for (const ticket of Object.values(confirmations)) {
      if (ticket.status === 'consumed' && !consumedRef.current.has(ticket.id)) {
        consumedRef.current.add(ticket.id);
        void projects.reload();
      }
    }
  }, [confirmations, projects.reload]);

  /** 固定了岗位：正文末尾追加引用行（Agent 据此识别岗位）+ 结构化 `pinned_job_id`（服务端校验方向）。 */
  const send = useCallback(
    async (text: string) => {
      if (!canSend) return;
      setError(null);
      try {
        await api.agent.prompt(pinnedJob ? withPinnedLine(text, pinnedJob) : text, pinnedJob?.id);
      } catch (e) {
        if (pinnedJob && isPinnedRejected(e)) {
          onUnpin();
          setError(t('chat.pinnedGone'));
          return;
        }
        setError(errorMessage(e));
      }
    },
    [canSend, pinnedJob, onUnpin, t],
  );

  /** 失败重发绕过普通 send：原样重放请求，即使当前固定了另一个岗位也不能改投或取消它。 */
  const resend = async (request: ResendablePrompt) => {
    if (!canSend) return;
    setError(null);
    try {
      await api.agent.prompt(request.text, request.pinnedJobId ?? undefined);
    } catch (e) {
      setError(errorMessage(e));
    }
  };

  const restart = async () => {
    if (restarting) return;
    setRestarting(true);
    setError(null);
    try {
      if (!(await confirmAndAbortStreaming(status, t('common.interruptStreamingConfirm')))) return;
      await api.agent.restart();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setRestarting(false);
    }
  };

  const placeholder = !projects.projectId
    ? t('project.none')
    : status === 'no_model'
      ? t('chat.placeholderNoModel')
      : status === 'streaming'
        ? t('chat.placeholderBusy')
        : !ready
          ? t('chat.placeholderNotReady')
          : t('chat.placeholder');

  /** 只在 Pi 明确 Ready 后允许通知；超时、异常与不可恢复状态都必须阻断 prompt（逻辑在 agent/ready.ts）。 */
  const waitReady = () => waitForReady({ translate: (key, options) => t(key, options) });
  const readyFailure = (result: ReadyWaitFailure) => readyFailureReason(result, (key, options) => t(key, options));

  /** approved 票据只补发通知，不再次 approve；失败保留票据状态并允许用户手动重试。 */
  const notifyApproved = async (ticket: Ticket) => {
    onNotice(t('chat.waitingReady'));
    const waited = await waitReady();
    if (!waited.ok) {
      setError(t('chat.approvedWaitFailed', { reason: readyFailure(waited) }));
      return;
    }
    try {
      await api.agent.prompt(t('chat.approvedPrompt', { id: ticket.id, action: ticket.action }));
    } catch (e) {
      setError(t('chat.approvedNotifyFailed', { message: errorMessage(e) }));
    }
  };

  const translate: TranslateFn = (key, options) => t(key, options);
  /** 界面发起的平台写票据：origin 决定路径，内存 Map 只缓存执行参数；刷新后从票据 preview 补回。 */
  const isUiWrite = (ticket: Ticket) => ticketOrigin(ticket) === 'ui';
  const executeUiWrite = async (ticket: Ticket) => {
    const args = uiWriteTickets[ticket.id] ?? uiWriteArgsFromTicket(ticket);
    const path = writePathAction(ticket.action);
    if (!args || !path) return;
    onWriteOutcome(await api.messaging.execute(path, args.jobId, writeExecuteBody(ticket.id, args), projects.projectId ?? undefined));
  };
  const ticketError = (ticket: Ticket, e: unknown) => setError(isPlatformWriteAction(ticket.action) ? writeErrorText(e, translate) : errorMessage(e));

  const approve = async (ticket: Ticket) => {
    if (busyTicket) return;
    setBusyTicket(ticket.id);
    setError(null);
    try {
      await api.confirmations.approve(ticket.id);
      if (isUiWrite(ticket)) await executeUiWrite(ticket);
      else await notifyApproved(ticket);
    } catch (e) {
      ticketError(ticket, e);
    } finally {
      setBusyTicket(null);
    }
  };

  const retryApproved = async (ticket: Ticket) => {
    if (busyTicket) return;
    setBusyTicket(ticket.id);
    setError(null);
    try {
      if (isUiWrite(ticket)) await executeUiWrite(ticket);
      else await notifyApproved(ticket);
    } catch (e) {
      ticketError(ticket, e);
    } finally {
      setBusyTicket(null);
    }
  };

  /** 「编辑并重新预览」（M4）：新文本再走 REST 预览——服务端把本票据置 rejected(superseded) 并出新票，新票按界面路径执行。 */
  const repreview = async (ticket: Ticket, text: string) => {
    const path = writePathAction(ticket.action);
    if (!path || ticket.job_id === null) return;
    const result = await api.messaging.preview(path, ticket.job_id, { channel: ticketChannel(ticket), text }, projects.projectId ?? undefined);
    if (!result.requires_confirmation) {
      // 重新预览就判定目标已达成（如 5 分钟内已发过同样文本）：没有新票，作废本票并直接报结论
      await api.confirmations.reject(ticket.id, 'user_rejected').catch(() => undefined);
      onWriteOutcome(result.outcome);
      return;
    }
    const args = uiWriteArgsFromPreview(ticket.action, ticket.job_id, result.preview);
    if (args) onRegisterUiWrite(result.confirmation_id, args);
    onNotice(t('chat.writeRepreviewed'));
  };

  const reject = async (ticket: Ticket) => {
    if (busyTicket) return;
    setBusyTicket(ticket.id);
    setError(null);
    try {
      await api.confirmations.reject(ticket.id, 'user_rejected');
      // 界面发起的票据没有等待重放的 Agent，不需要通知
      if (isUiWrite(ticket)) return;
      const waited = await waitReady();
      if (!waited.ok) {
        setError(t('chat.rejectedWaitFailed', { reason: readyFailure(waited) }));
        return;
      }
      try {
        await api.agent.prompt(t('chat.rejectedPrompt', { id: ticket.id, action: ticket.action }));
      } catch (e) {
        setError(t('chat.rejectedNotifyFailed', { message: errorMessage(e) }));
      }
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusyTicket(null);
    }
  };

  const tickets = Object.values(confirmations).sort((a, b) => a.expires_at.localeCompare(b.expires_at));
  const pendingTickets = tickets.filter((ticket) => ticket.status !== 'consumed');

  if (!projects.projectId) {
    return (
      <div className="flex h-full flex-col">
        <Header projectLabel={projects.current?.name ?? null} stream={stream} />
        {projects.loading ? <div className="flex flex-1 items-center justify-center text-sm text-ink-3">{t('common.loading')}</div> : <NoProject onCreate={projects.create} />}
      </div>
    );
  }

  return (
    <div className="flex h-full flex-col">
      <Header projectLabel={projects.current?.name ?? null} stream={stream} />

      <OnboardingChecklist
        onboarding={onboarding}
        projectId={projects.projectId}
        loginState={tasks.loginState}
        onOpenSettings={onOpenSettings}
        onOpenProfile={onOpenProfile}
        onNotice={onNotice}
      />

      {status === 'no_model' && !(onboarding.visible && modelTodo) ? (
        <div className="mx-6 mt-3 flex items-start gap-3 rounded-lg border border-warn/40 bg-warn-soft px-4 py-3 text-sm">
          <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-warn" />
          <div className="flex-1">
            <div className="font-medium text-ink">{t('chat.noModelTitle')}</div>
            <div className="text-ink-2">{t('chat.noModelBody')}</div>
          </div>
          <button type="button" onClick={onOpenSettings} className="rounded-md bg-accent px-3 py-1.5 text-sm font-medium text-white hover:bg-accent-hover">
            {t('chat.goToSettings')}
          </button>
        </div>
      ) : null}

      {failure && failureKey !== dismissedFailure ? (
        <div className="mx-6 mt-3 flex items-start gap-3 rounded-lg border border-bad/40 bg-bad-soft px-4 py-3 text-sm">
          <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-bad" />
          <div className="min-w-0 flex-1">
            <div className="font-medium text-ink">{t(FAILURE_TITLE[failure.class])}</div>
            <div className="text-ink-2">{t(FAILURE_HINT[failure.class])}</div>
            <div className="mt-1 truncate font-mono text-xs text-ink-3" title={failure.message}>
              {failure.message || t('message.error')}
            </div>
          </div>
          <div className="flex shrink-0 items-center gap-2">
            {resendable !== null ? (
              <button type="button" disabled={!canSend} onClick={() => void resend(resendable)} className="rounded-md bg-accent px-3 py-1.5 font-medium text-white hover:bg-accent-hover disabled:opacity-50">
                {t('chat.resendLast')}
              </button>
            ) : null}
            <button type="button" onClick={onOpenSettings} className="rounded-md border border-border bg-panel px-3 py-1.5 text-ink-2 hover:bg-hover">
              {t('chat.checkModel')}
            </button>
            <button type="button" onClick={() => setDismissedFailure(failureKey)} className="p-0.5 text-ink-3 hover:text-ink" title={t('common.close')}>
              <X className="h-4 w-4" />
            </button>
          </div>
        </div>
      ) : null}

      {status === 'crashed' ? (
        <div className="mx-6 mt-3 rounded-lg border border-bad/40 bg-bad-soft px-4 py-3 text-sm">
          <div className="flex items-center gap-2">
            <AlertTriangle className="h-4 w-4 shrink-0 text-bad" />
            <span className="font-medium text-ink">{t('chat.crashedTitle')}</span>
            <button
              type="button"
              disabled={restarting}
              onClick={() => void restart()}
              className="ml-auto inline-flex items-center gap-1 rounded-md border border-border bg-panel px-2 py-1 text-xs text-ink-2 hover:bg-hover"
            >
              <RefreshCw className={`h-3 w-3 ${restarting ? 'animate-spin' : ''}`} />
              {t('chat.restart')}
            </button>
          </div>
          {snapshot?.error ? <div className="mt-1 text-ink-2">{snapshot.error}</div> : null}
          {snapshot?.stderr_tail?.length ? (
            <pre className="mt-2 max-h-32 overflow-auto rounded bg-panel/80 p-2 font-mono text-xs text-ink-2">{snapshot.stderr_tail.join('\n')}</pre>
          ) : null}
        </div>
      ) : null}

      {error ? (
        <div className="mx-6 mt-3 flex items-start gap-2 rounded-lg border border-bad/40 bg-bad-soft px-4 py-2 text-sm text-bad">
          <span className="flex-1 break-words">{error}</span>
          <button type="button" onClick={() => setError(null)} className="p-0.5 hover:text-ink" title={t('common.close')}>
            <X className="h-4 w-4" />
          </button>
        </div>
      ) : null}

      {interview.stale ? <ResumeBanner key={interview.stale.id} interview={interview.stale} projectId={projects.projectId} stream={stream} onResume={onResumeInterview} /> : null}
      <InterviewBanner stream={stream} projectId={projects.projectId} interview={interview.current} onDismiss={interview.dismiss} onOpenInterview={onOpenInterview} />

      <div className="min-h-0 flex-1">
        <MessageList
          items={items}
          retry={retry}
          pendingMessage={pendingMessage}
          toolRuns={toolRuns}
          emptyText={t('chat.empty')}
          onProfileRef={onProfileRef}
          onOpenReview={onOpenReview}
          onOpenTailored={onOpenTailored}
          focusToolCallId={focusToolCallId}
          onFocusHandled={onFocusHandled}
        />
      </div>

      {pendingTickets.length > 0 ? (
        <div className="mx-6 mb-2 max-h-72 space-y-2 overflow-y-auto">
          {pendingTickets.map((ticket) => (
            <ConfirmationCard
              key={ticket.id}
              ticket={ticket}
              busy={busyTicket === ticket.id}
              disabled={busyTicket !== null}
              onApprove={approve}
              onReject={reject}
              onRetry={retryApproved}
              writeOrigin={isUiWrite(ticket) ? 'ui' : 'agent'}
              onRepreview={repreview}
              onFocusBrowser={onFocusBrowser}
              onOpenJob={onOpenJob}
            />
          ))}
        </div>
      ) : null}

      <div className="px-6 pb-4">
        {pinnedJob ? (
          <div className="mb-2 flex items-center gap-2 rounded-lg border border-accent/40 bg-accent-soft/40 px-3 py-1.5 text-xs">
            <Pin className="h-3.5 w-3.5 shrink-0 text-accent" />
            <span className="shrink-0 text-ink-2">{t('chat.pinnedLabel')}</span>
            <span className="truncate font-medium text-ink">{jobLabel(pinnedJob)}</span>
            <span className="ml-auto shrink-0 text-ink-3">{t('chat.pinnedHint')}</span>
            <button type="button" onClick={onUnpin} className="shrink-0 rounded p-0.5 text-ink-3 hover:bg-hover hover:text-ink" title={t('chat.unpin')}>
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
        ) : null}
        <ChatInput
          disabled={!canSend}
          placeholder={placeholder}
          streaming={status === 'streaming'}
          commands={commands}
          draft={draft}
          onDraftConsumed={onDraftConsumed}
          onSend={(text) => void send(text)}
          onStop={() => api.agent.abort().catch((e) => setError(errorMessage(e)))}
        />
      </div>
    </div>
  );
}

function Header({ projectLabel, stream }: { projectLabel: string | null; stream: ReturnType<typeof useAgentStream> }) {
  const { t } = useTranslation();
  const { snapshot } = stream;
  return (
    <header className="app-drag flex h-10 shrink-0 items-center gap-3 border-b border-border bg-panel px-4 pr-36">
      <div className="app-no-drag flex min-w-0 items-center gap-2 text-sm">
        <span className="truncate font-medium text-ink">{projectLabel ?? t('project.none')}</span>
        {snapshot ? <StatusBadge status={snapshot.status} /> : null}
        {snapshot?.model ? <span className="truncate text-xs text-ink-3">{snapshot.model.name || `${snapshot.model.provider}/${snapshot.model.id}`}</span> : null}
        {snapshot?.health_tools !== undefined ? <span className="text-xs text-ink-3">· {t('settings.healthTools')} {snapshot.health_tools}</span> : null}
      </div>
      <div className="app-no-drag ml-auto">
        <ConnectionIndicator state={stream.connection} />
      </div>
    </header>
  );
}

function NoProject({ onCreate }: { onCreate: (name: string) => Promise<boolean> }) {
  const { t } = useTranslation();
  const [name, setName] = useState('');
  const [busy, setBusy] = useState(false);
  const submit = async () => {
    const trimmed = name.trim();
    if (!trimmed || busy) return;
    setBusy(true);
    const ok = await onCreate(trimmed);
    setBusy(false);
    if (ok) setName('');
  };
  return (
    <div className="flex flex-1 items-center justify-center p-6">
      <div className="w-full max-w-md rounded-xl border border-border bg-panel p-6 shadow-sm">
        <h2 className="text-base font-semibold text-ink">{t('project.none')}</h2>
        <p className="mt-1 text-sm text-ink-2">{t('project.createHint')}</p>
        <div className="mt-4 flex gap-2">
          <input
            value={name}
            onChange={(event) => setName(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Enter') void submit();
            }}
            placeholder={t('project.namePlaceholder')}
            className="min-w-0 flex-1 rounded-md border border-border bg-canvas px-3 py-2 text-sm text-ink placeholder:text-ink-3"
          />
          <button type="button" disabled={!name.trim() || busy} onClick={() => void submit()} className="rounded-md bg-accent px-4 py-2 text-sm font-medium text-white hover:bg-accent-hover disabled:opacity-50">
            {t('project.create')}
          </button>
        </div>
      </div>
    </div>
  );
}
