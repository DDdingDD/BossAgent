// 面试页（M5，PRD §3.8 / F-08；ARCH §17）：左栏历史列表（按状态筛选），右栏详情——基本信息、问答记录（按题号分组，
// 题号 0 为开场与总评）、已完成时的报告（InterviewReport：总分 / 雷达图 / 维度表 / 逐题点评 / JD 对照 / 建议）。
// 进行中可放弃（REST /abort）；「回到面试」（M6，F-08-07）切回这场面试绑定的 Pi 会话并回到对话页——绑定在别的会话上时
// 条目与详情标出「在别的会话中」；「重新面试」打开配置弹窗 → 对话页；已完成且有简历建议可「转入简历建议」
// （服务端只发一条 Agent 提示词，草案仍由 Agent 生成并经确认）。创建与完成只走 MCP 两段确认（对话页），这里没有生成动作。
// 列表与详情在收到 `interview.update`（问答每落库一次发一条）后重读，不本地改数；`outline` 不出 REST，页面也不渲染它。

import { useCallback, useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Briefcase, CalendarDays, CornerUpLeft, FolderOpen, LoaderCircle, MessageSquare, RefreshCw } from 'lucide-react';
import { ApiError, api, errorMessage } from '../api';
import { PageHeader } from '../components/PageHeader';
import type { useAgentStream } from '../hooks/useAgentStream';
import type { useProjects } from '../hooks/useProjects';
import { BUTTON, CHIP, HINT, PRIMARY, SECTION, SELECT } from '../profile/styles';
import { folderOf } from '../resumes/tailored';
import { InterviewConfigModal } from '../interviews/InterviewConfigModal';
import { InterviewReport } from '../interviews/InterviewReport';
import { interviewDifficultyLabel, interviewModeLabel, interviewStatusLabel } from '../interviews/config';
import { interviewSeq, targetText } from '../interviews/progress';
import { resumeDisabledReason } from '../interviews/resume';
import { groupMessages, hasAnswer, isSkipped, type QuestionGroup } from '../interviews/report';
import type { InterviewDetail, InterviewMessage, InterviewStatus, InterviewSummary, JobBrief } from '../types';
import { formatTime } from '../util';

interface InterviewsProps {
  projects: ReturnType<typeof useProjects>;
  stream: ReturnType<typeof useAgentStream>;
  onNotice: (message: string) => void;
  /** 其他页面要定位的那场面试（抽屉「模拟面试记录」/ 对话页横幅「查看报告」）；接手后经 onFocusHandled 清空。 */
  focusId: number | null;
  onFocusHandled: () => void;
  /** 「重新面试」：把岗位固定到对话并预填 mock-interview 命令；「转入简历建议」成功后切到对话页（不带草稿）。 */
  onDiscuss: (job: JobBrief, draft?: string) => void;
  /** 报告证据徽标 `[P-n]`：切到档案页定位。 */
  onProfileRef: (id: number) => void;
  /** 「回到岗位」：切到岗位页并打开该岗位的抽屉。 */
  onBackToJob: (jobId: number) => void;
  /** 「回到面试」（M6，F-08-07）：切回这场面试绑定的 Pi 会话并回到对话页（会话已不存在 / 失败时由 App 提示，返回 false）。 */
  onResumeInterview: (interview: InterviewSummary) => Promise<boolean>;
}

const STATUS_FILTERS: ('' | InterviewStatus)[] = ['', 'active', 'completed', 'aborted'];
const STATUS_TONE: Record<string, string> = {
  active: 'bg-accent-soft text-accent',
  completed: 'bg-ok-soft text-ok',
  aborted: 'bg-raised text-ink-3',
};
const ABORT_BUTTON = 'inline-flex items-center gap-1 rounded-md border border-bad/40 bg-panel px-2 py-1 text-xs text-bad hover:bg-bad-soft disabled:cursor-default disabled:opacity-50';
const BADGE = 'rounded-full px-1.5 py-0 text-[11px]';

/** 详情里去掉 plan / report / messages 的摘要（定位一场不在当前筛选里的面试时插进列表用）。 */
function summaryOf(detail: InterviewDetail): InterviewSummary {
  return {
    id: detail.id,
    project_id: detail.project_id,
    job_id: detail.job_id,
    job: detail.job,
    mode: detail.mode,
    difficulty: detail.difficulty,
    question_target: detail.question_target,
    status: detail.status,
    pi_session_id: detail.pi_session_id,
    asked: detail.asked,
    answered: detail.answered,
    hint_count: detail.hint_count,
    skip_count: detail.skip_count,
    total_score: detail.total_score,
    started_at: detail.started_at,
    ended_at: detail.ended_at,
  };
}

/** 问答记录的一行：左侧是角色，右侧是原文；界面发起的提示 / 跳过（系统行）的正文是协议标记，给用户看的是本地化说明。 */
function MessageRow({ message }: { message: InterviewMessage }) {
  const { t } = useTranslation();
  const system = message.role === 'system';
  const label = t(`interviews.role.${message.role}`, { defaultValue: message.role });
  const tone = system ? 'text-warn' : message.role === 'candidate' ? 'text-accent' : 'text-ink-3';
  const content = system ? t(message.kind === 'skip' ? 'interviews.page.systemSkip' : 'interviews.page.systemHint') : message.content;
  return (
    <li className="flex gap-2 text-sm">
      <span className={`w-14 shrink-0 ${tone}`}>{label}</span>
      <span className={`min-w-0 flex-1 whitespace-pre-wrap break-words ${system ? 'text-ink-3' : 'text-ink'}`}>
        {content}
        {!system && message.kind === 'summary' ? <span className={`ml-2 ${BADGE} bg-raised text-ink-3`}>{t('interviews.kind.summary')}</span> : null}
      </span>
    </li>
  );
}

function Transcript({ groups }: { groups: QuestionGroup[] }) {
  const { t } = useTranslation();
  return (
    <section className="border-t border-border px-4 py-3">
      <h3 className={SECTION}>{t('interviews.page.transcript')}</h3>
      {groups.length === 0 ? <div className="mt-2 text-sm text-ink-3">{t('interviews.page.noMessages')}</div> : null}
      <ol className="mt-2 space-y-3">
        {groups.map((group) => (
          <li key={group.question_no} className="rounded-lg border border-border bg-canvas px-3 py-2">
            <div className="flex flex-wrap items-center gap-2 text-xs text-ink-3">
              <span className="font-medium text-ink-2">
                {group.question_no === 0 ? t('interviews.page.opening') : t('interviews.report.questionTitle', { n: group.question_no })}
              </span>
              {isSkipped(group) ? <span className={`${BADGE} bg-warn-soft text-warn`}>{t('interviews.page.skipped')}</span> : null}
              {group.question_no > 0 && !hasAnswer(group) ? <span>{t('interviews.page.noAnswer')}</span> : null}
            </div>
            <ul className="mt-1.5 space-y-1.5">
              {group.messages.map((message) => (
                <MessageRow key={message.id} message={message} />
              ))}
            </ul>
          </li>
        ))}
      </ol>
    </section>
  );
}

export function Interviews({ projects, stream, onNotice, focusId, onFocusHandled, onDiscuss, onProfileRef, onBackToJob, onResumeInterview }: InterviewsProps) {
  const { t } = useTranslation();
  const projectId = projects.projectId;
  const [status, setStatus] = useState<'' | InterviewStatus>('');
  const [summaries, setSummaries] = useState<InterviewSummary[]>([]);
  const [listLoading, setListLoading] = useState(false);
  const [listError, setListError] = useState<string | null>(null);
  const [listNonce, setListNonce] = useState(0);
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [detail, setDetail] = useState<InterviewDetail | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [busy, setBusy] = useState<'resume' | 'abort' | 'toSuggestions' | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [restartJob, setRestartJob] = useState<JobBrief | null>(null);
  // 任何一场面试有变化（创建 / 问答落库 / 快捷动作 / 完成 / 中止）→ 列表与详情重读
  const updatedSeq = interviewSeq(stream.interview);
  const dataRevision = stream.dataRevision;
  // 「回到面试」要切会话（会先打断正在生成的回复）：Agent 正忙 / Pi 未运行时不可点，放弃不受影响
  const resumeBlocked = resumeDisabledReason(stream.snapshot?.status ?? null);
  const resumeTitle = resumeBlocked === 'busy' ? t('interviews.resume.disabledBusy') : resumeBlocked === 'offline' ? t('interviews.resume.disabledOffline') : t('interviews.page.resumeHint');

  const bumpList = useCallback(() => setListNonce((n) => n + 1), []);

  // 换方向：选中 / 详情 / 操作状态都只对旧方向有意义
  useEffect(() => {
    setSelectedId(null);
    setDetail(null);
    setActionError(null);
    setRestartJob(null);
  }, [projectId]);

  useEffect(() => {
    if (projectId === null) {
      setSummaries([]);
      setListError(null);
      setListLoading(false);
      return undefined;
    }
    let cancelled = false;
    setListLoading(true);
    api.interviews
      .list(status === '' ? {} : { status }, projectId)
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
  }, [projectId, status, listNonce, updatedSeq, dataRevision]);

  // 没有选中时默认看最近的一场
  useEffect(() => {
    if (selectedId === null && summaries.length > 0) setSelectedId(summaries[0].id);
  }, [selectedId, summaries]);

  // 深链：列表里找到就选中；没有（不在当前筛选里 / 列表还没刷新）就按 id 读一次
  useEffect(() => {
    if (focusId === null || projectId === null || listLoading) return undefined;
    const known = summaries.find((item) => item.id === focusId) ?? null;
    if (known) {
      setSelectedId(known.id);
      onFocusHandled();
      return undefined;
    }
    let cancelled = false;
    api.interviews
      .get(focusId, projectId)
      .then((latest) => {
        if (cancelled) return;
        setSummaries((prev) => (prev.some((item) => item.id === latest.id) ? prev : [summaryOf(latest), ...prev]));
        setSelectedId(latest.id);
        onFocusHandled();
      })
      .catch((e: unknown) => {
        if (cancelled) return;
        onNotice(e instanceof ApiError && e.status === 404 ? t('interviews.page.missing') : t('interviews.page.loadFailed', { message: errorMessage(e) }));
        onFocusHandled();
      });
    return () => {
      cancelled = true;
    };
  }, [focusId, summaries, listLoading, projectId, onNotice, onFocusHandled, t]);

  useEffect(() => {
    if (selectedId === null || projectId === null) {
      setDetail(null);
      setDetailError(null);
      return undefined;
    }
    let cancelled = false;
    setDetailLoading(true);
    api.interviews
      .get(selectedId, projectId)
      .then((latest) => {
        if (cancelled) return;
        setDetail(latest);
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
  }, [selectedId, projectId, updatedSeq, dataRevision]);

  const resume = async () => {
    if (!detail || busy || resumeBlocked) return;
    setBusy('resume');
    setActionError(null);
    try {
      // 成功后 App 已切到对话页（那场面试绑定的会话成为当前会话）；会话已不存在时 App 提示，留在本页仍可放弃
      await onResumeInterview(detail);
    } catch (e) {
      setActionError(t('interviews.resume.failed', { message: errorMessage(e) }));
    } finally {
      setBusy(null);
    }
  };

  const abort = async () => {
    if (!detail || busy) return;
    if (!window.confirm(t('interviews.banner.abortConfirm'))) return;
    setBusy('abort');
    setActionError(null);
    try {
      await api.interviews.abort(detail.id, projectId ?? undefined);
      // 新摘要由 interview.update 事件带回（列表与详情随之重读）
    } catch (e) {
      setActionError(t('interviews.page.actionFailed', { message: errorMessage(e) }));
    } finally {
      setBusy(null);
    }
  };

  const toSuggestions = async () => {
    if (!detail || busy) return;
    setBusy('toSuggestions');
    setActionError(null);
    try {
      await api.interviews.toSuggestions(detail.id, projectId ?? undefined);
      onNotice(t('interviews.page.toSuggestionsSent'));
      // 去对话页看 Agent 生成草案（岗位固定，后续消息仍带岗位引用行）
      onDiscuss(detail.job);
    } catch (e) {
      setActionError(t('interviews.page.actionFailed', { message: errorMessage(e) }));
    } finally {
      setBusy(null);
    }
  };

  const openFolder = (filePath: string) => {
    const folder = folderOf(filePath);
    if (!folder) return;
    window.bossagentDesktop?.openPath(folder).catch((e: unknown) => onNotice(t('interviews.page.openFileFailed', { message: String(e) })));
  };

  if (projectId === null) {
    return (
      <div className="flex h-full flex-col">
        <PageHeader title={t('app.nav.interviews')} />
        <div className="p-6 text-sm text-ink-3">{t('interviews.page.noProject')}</div>
      </div>
    );
  }

  const groups = detail ? groupMessages(detail.messages) : [];
  const canSuggest = detail !== null && detail.status === 'completed' && detail.report !== null && detail.report.resume_suggestions.length > 0;
  const reportFolder = detail?.report?.file_path ? folderOf(detail.report.file_path) : null;
  // 进行中的面试绑定在别的 Pi 会话上（重启后没回到原会话 / 用户切走了）：标出来，「回到面试」把它切回来
  const currentSessionId = stream.snapshot?.session?.id ?? null;
  const inOtherSession = (item: InterviewSummary) => item.status === 'active' && item.pi_session_id !== currentSessionId;

  return (
    <div className="flex h-full flex-col">
      <PageHeader title={t('app.nav.interviews')} />
      <div className="flex min-h-0 flex-1">
        <aside className="flex w-72 shrink-0 flex-col border-r border-border">
          <div className="flex items-center justify-between border-b border-border px-4 py-2">
            <h3 className={SECTION}>{t('interviews.page.listTitle')}</h3>
            <button type="button" disabled={listLoading} onClick={bumpList} className="p-1 text-ink-3 hover:text-ink" title={t('jobs.filter.refresh')}>
              <RefreshCw className={`h-3.5 w-3.5 ${listLoading ? 'animate-spin' : ''}`} />
            </button>
          </div>
          <div className="border-b border-border px-4 py-2">
            <select value={status} onChange={(event) => setStatus(event.target.value as '' | InterviewStatus)} className={`${SELECT} w-full`} aria-label={t('interviews.page.filterLabel')}>
              {STATUS_FILTERS.map((value) => (
                <option key={value || 'all'} value={value}>
                  {value === '' ? t('interviews.page.filterAll') : interviewStatusLabel(value, t)}
                </option>
              ))}
            </select>
          </div>
          {listError ? <div className="mx-3 mt-2 text-xs text-bad">{t('interviews.page.loadFailed', { message: listError })}</div> : null}
          {!listError && summaries.length === 0 ? (
            <div className="px-4 py-6 text-sm text-ink-3">
              {listLoading ? t('common.loading') : t('interviews.page.empty')}
              <div className="mt-1 text-xs">{t('interviews.page.emptyDetail')}</div>
            </div>
          ) : null}
          <ul className="min-h-0 flex-1 space-y-1.5 overflow-y-auto px-2 py-2">
            {summaries.map((summary) => (
              <li key={summary.id}>
                <button
                  type="button"
                  onClick={() => setSelectedId(summary.id)}
                  className={`w-full rounded-lg border px-3 py-2 text-left hover:bg-hover ${summary.id === selectedId ? 'border-accent bg-accent-soft/30' : 'border-border'}`}
                >
                  <div className="flex items-start gap-2">
                    <div className="min-w-0 flex-1">
                      <div className="truncate text-sm text-ink">{summary.job.title}</div>
                      <div className="mt-0.5 truncate text-xs text-ink-2">{summary.job.company}</div>
                    </div>
                    <span className={`shrink-0 ${BADGE} ${STATUS_TONE[summary.status] ?? STATUS_TONE.aborted}`}>{interviewStatusLabel(summary.status, t)}</span>
                    {inOtherSession(summary) ? <span className={`shrink-0 ${BADGE} bg-warn-soft text-warn`}>{t('interviews.page.inOtherSession')}</span> : null}
                  </div>
                  <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-xs text-ink-3">
                    <span>{interviewModeLabel(summary.mode, t)}</span>
                    <span>{t('interviews.page.itemMeta', { asked: summary.asked, target: targetText(summary) })}</span>
                    {summary.total_score !== null ? <span className="font-medium text-ink-2">{t('interviews.page.score', { score: summary.total_score })}</span> : null}
                    <span className="ml-auto">{formatTime(summary.started_at)}</span>
                  </div>
                </button>
              </li>
            ))}
          </ul>
        </aside>

        <section className="flex min-w-0 flex-1 flex-col">
          {detail === null ? (
            <div className="flex flex-1 items-center justify-center text-sm text-ink-3">
              {detailLoading ? t('common.loading') : detailError ? t('interviews.page.loadFailed', { message: detailError }) : t('interviews.page.selectHint')}
            </div>
          ) : (
            <>
              <header className="shrink-0 border-b border-border px-4 py-3">
                <div className="flex items-start gap-3">
                  <div className="min-w-0 flex-1">
                    <h3 className="truncate text-base font-semibold text-ink">{detail.job.title}</h3>
                    <div className="text-xs text-ink-3">{[detail.job.company, detail.job.city, detail.job.salary_text].filter(Boolean).join(' · ')}</div>
                    <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-ink-3">
                      <span className={`${BADGE} ${STATUS_TONE[detail.status] ?? STATUS_TONE.aborted}`}>{interviewStatusLabel(detail.status, t)}</span>
                      {inOtherSession(detail) ? <span className={`${BADGE} bg-warn-soft text-warn`}>{t('interviews.page.inOtherSession')}</span> : null}
                      <span>
                        {interviewModeLabel(detail.mode, t)} · {interviewDifficultyLabel(detail.difficulty ?? 'auto', t)} ·{' '}
                        {t(detail.plan.based_on_resume ? 'interviews.page.basedOnResumeYes' : 'interviews.page.basedOnResumeNo')}
                      </span>
                      <span>
                        {t('interviews.page.progress', { asked: detail.asked, target: targetText(detail), answered: detail.answered, hints: detail.hint_count, skips: detail.skip_count })}
                      </span>
                      <span>{t('interviews.page.started', { time: formatTime(detail.started_at) })}</span>
                      {detail.ended_at ? <span>{t('interviews.page.ended', { time: formatTime(detail.ended_at) })}</span> : null}
                      {detailLoading ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" aria-label={t('common.loading')} /> : null}
                    </div>
                  </div>
                  <div className="flex shrink-0 flex-wrap items-center justify-end gap-1.5">
                    {detail.status === 'active' ? (
                      <>
                        <button type="button" disabled={busy !== null || resumeBlocked !== null} onClick={() => void resume()} className={`${BUTTON} border-accent/60 text-accent`} title={resumeTitle}>
                          {busy === 'resume' ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <CornerUpLeft className="h-3.5 w-3.5" />}
                          {t('interviews.resume.resume')}
                        </button>
                        <button type="button" disabled={busy !== null} onClick={() => void abort()} className={ABORT_BUTTON}>
                          {busy === 'abort' ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : null}
                          {t('interviews.page.abort')}
                        </button>
                      </>
                    ) : null}
                    {canSuggest ? (
                      <button type="button" disabled={busy !== null} onClick={() => void toSuggestions()} className={PRIMARY} title={t('interviews.page.toSuggestionsHint')}>
                        {busy === 'toSuggestions' ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <MessageSquare className="h-3.5 w-3.5" />}
                        {t('interviews.page.toSuggestions')}
                      </button>
                    ) : null}
                    <button type="button" onClick={() => setRestartJob(detail.job)} className={BUTTON} title={t('interviews.page.restartHint')}>
                      <CalendarDays className="h-3.5 w-3.5" />
                      {t('interviews.page.restart')}
                    </button>
                    <button type="button" onClick={() => onBackToJob(detail.job_id)} className={BUTTON} title={t('resume.tailored.backToJobHint')}>
                      <Briefcase className="h-3.5 w-3.5" />
                      {t('interviews.page.backToJob')}
                    </button>
                    {reportFolder && window.bossagentDesktop ? (
                      <button
                        type="button"
                        onClick={() => {
                          if (detail.report?.file_path) openFolder(detail.report.file_path);
                        }}
                        className={BUTTON}
                        title={t('interviews.page.openFileHint', { folder: reportFolder })}
                      >
                        <FolderOpen className="h-3.5 w-3.5" />
                        {t('interviews.page.openFile')}
                      </button>
                    ) : null}
                  </div>
                </div>
                {actionError ? <div className="mt-2 text-xs text-bad">{actionError}</div> : null}
              </header>

              <div className="min-h-0 flex-1 overflow-y-auto">
                <section className="border-b border-border px-4 py-3">
                  <h3 className={SECTION}>{t('interviews.page.planTitle')}</h3>
                  <div className="mt-2 flex flex-wrap gap-1.5">
                    {detail.plan.dimensions.map((dimension) => (
                      <span key={dimension.key} className={CHIP} title={t('interviews.page.weightTitle', { weight: dimension.weight })}>
                        {dimension.name}
                        <span className="ml-1 text-ink-3">{t('interviews.report.weightValue', { weight: dimension.weight })}</span>
                      </span>
                    ))}
                  </div>
                  <div className={HINT}>{t('interviews.page.planHint')}</div>
                  {detail.status === 'active' ? <div className="mt-2 rounded-lg border border-accent/40 bg-accent-soft/40 px-3 py-2 text-xs text-ink-2">{t('interviews.page.activeNote')}</div> : null}
                  {detail.status === 'aborted' ? <div className="mt-2 rounded-lg border border-warn/40 bg-warn-soft px-3 py-2 text-xs text-warn">{t('interviews.page.abortedNote')}</div> : null}
                </section>

                {detail.report !== null ? (
                  <section className="border-b border-border px-4 py-3">
                    <h3 className="text-sm font-semibold text-ink">{t('interviews.report.title')}</h3>
                    <div className="mt-3">
                      <InterviewReport detail={detail} groups={groups} onProfileRef={onProfileRef} />
                    </div>
                  </section>
                ) : null}

                <Transcript groups={groups} />
              </div>
            </>
          )}
        </section>
      </div>

      {restartJob ? (
        <InterviewConfigModal
          job={restartJob}
          onClose={() => setRestartJob(null)}
          onStart={(draft) => {
            setRestartJob(null);
            onDiscuss(restartJob, draft);
          }}
        />
      ) : null}
    </div>
  );
}
