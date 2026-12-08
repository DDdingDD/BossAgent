// 岗位详情抽屉（PRD F-06-02）：岗位页内右侧面板，读取 GET /api/jobs/:id（读取即清零 is_new）。
// 展示 JD / 公司 / HR / 粗评分与理由 / 福利 + 「在 BOSS 直聘查看」外链；M2 加入 Agent 评估区（已覆盖的 `[P-n]` 可点击定位）
// 与候选区（加入候选 / 可达状态下拉 / 备注 / 移出候选，写操作走 REST，成功后就地重拉详情）；
// M3 加入 Agent 入口（与 Agent 讨论 / 生成定制简历 / 建议审阅）与「定制简历」小节（related.resumes）。
// M4 加入「与 HR 沟通」小节（F-10-01…08）：内嵌脱敏会话 + 发送默认招呼 / 换微信 / 让 Agent 起草 / 刷新对话，
// 平台写一律经 REST 预览出票、在对话页的确认卡片上批准后才真实发送（ADR-015）。
// M5 加入「模拟面试」入口（配置弹窗 → 固定岗位并预填 mock-interview 命令，发送后由 Agent 出方案、确认卡片上批准）
// 与「模拟面试记录」小节（related.interviews，点击到面试页看报告）。

import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { ArrowLeftRight, CalendarDays, ExternalLink, FileText, LoaderCircle, MessageSquare, RefreshCw, Send, Sparkles, UserPlus, X } from 'lucide-react';
import { ApiError, api, errorMessage, type WritePathAction, type WritePreviewBody } from '../api';
import { parseProfileRef } from '../agent/profileRefs';
import { brandText, formatCoverage, formatScore, gateKey, locationText, scoreTone } from '../jobs/display';
import { NOTE_MAX_CHARS, isTerminal, normalizeNote, reachable, statusLabelKey } from '../jobs/candidates';
import type { JobsUpdated } from '../hooks/useAgentStream';
import { InterviewConfigModal } from '../interviews/InterviewConfigModal';
import { interviewModeLabel, interviewStatusLabel } from '../interviews/config';
import { TONE_BADGE, WRITE_ACTION_BY_PATH, deliveryLabelKey, deliveryTone, exchangeLabelKey, exchangeTone, needsSettings, outcomeLabelKey, uiWriteArgsFromPreview, writeErrorKey, type UiWriteArgs } from '../messaging/write';
import type { AgentAssessment, ConversationDetail, CoarseReasons, JobBrief, JobDetail } from '../types';
import { formatTime } from '../util';

interface JobDrawerProps {
  jobId: number;
  projectId: number | null;
  /** 当前方向岗位变更与断线后的权威重载代次。 */
  jobsUpdated: JobsUpdated | null;
  dataRevision: number;
  /** 当前岗位已成功保存定制简历的工具调用标识；变化时刷新 related.resumes。 */
  tailoredSaveKey: string;
  /** 当前岗位最近一次 `conversation.update` 的 seq（M4）：变化时重拉「与 HR 沟通」小节。 */
  conversationSeq: number;
  /** 当前岗位最近一次 `interview.update` 的 seq（M5）：变化时重拉「模拟面试记录」小节。 */
  interviewSeq: number;
  onClose: () => void;
  /** 详情读取成功后通知列表清零 is_new（服务端已清零）。 */
  onViewed: (id: number) => void;
  /** 候选写入结果的全局提示。 */
  onNotice: (message: string) => void;
  /** 点击评估里的 `[P-n]` 引用：切到档案页定位。 */
  onProfileRef?: (id: number) => void;
  /** 「与 Agent 讨论」/「生成定制简历」/「让 Agent 起草」/「模拟面试」：固定到对话（后几者带预填文本）。 */
  onDiscuss: (job: JobBrief, draft?: string) => void;
  /** 「模拟面试记录」小节：切到面试页并定位这场。 */
  onOpenInterview: (interviewId: number) => void;
  /** 「建议审阅」：切到「简历 → 建议审阅」并选中该岗位。 */
  onOpenReview: (jobId: number) => void;
  /** 「定制简历」小节：切到「简历 → 定制简历」并选中该份。 */
  onOpenTailored: (resumeId: number) => void;
  /** 界面发起的平台写票据（M4，ADR-015）：登记到 App，批准后由界面直接执行。 */
  onWriteTicket: (ticketId: string, args: UiWriteArgs) => void;
  /** 出票后切到对话页的确认卡片。 */
  onShowTickets: () => void;
  /** 熔断 / 登录态 / ChromeDriver 类错误 → 设置页。 */
  onOpenSettings: () => void;
  /** 当前岗位的 HR 未读消息数（M6，PRD F-06）：沟通小节读到详情（REST 读在服务端标记已读）后清零。 */
  unreadCount: number;
  /** 沟通小节成功读到会话详情后通知列表清掉该岗位的未读。 */
  onConversationRead: (id: number) => void;
}

const GATE_TONE = {
  matched: 'bg-ok-soft text-ok',
  near: 'bg-warn-soft text-warn',
  risk: 'bg-bad-soft text-bad',
  unknown: 'bg-canvas text-ink-3 border border-border',
} as const;

const CANDIDATE_TONE: Record<string, string> = {
  new: 'bg-accent-soft text-accent',
  triaging: 'bg-accent-soft text-accent',
  shortlisted: 'bg-ok-soft text-ok',
  applied: 'bg-ok-soft text-ok',
  interviewing: 'bg-ok-soft text-ok',
};

const VERDICT_TONE: Record<string, string> = {
  recommend: 'bg-ok-soft text-ok',
  review: 'bg-warn-soft text-warn',
  skip: 'bg-bad-soft text-bad',
};

const INTERVIEW_TONE: Record<string, string> = {
  active: 'bg-accent-soft text-accent',
  completed: 'bg-ok-soft text-ok',
  aborted: 'bg-canvas text-ink-3 border border-border',
};

const CHIP = 'rounded-full border border-border bg-canvas px-2 py-0.5 text-xs text-ink-2';
const SECTION = 'text-sm font-semibold text-ink';
const BUTTON = 'inline-flex items-center gap-1 rounded-md border border-border bg-raised px-2 py-1 text-xs text-ink-2 hover:bg-hover hover:text-ink disabled:cursor-default disabled:opacity-50';
const SELECT = 'rounded-md border border-border bg-canvas px-2 py-1 text-xs text-ink disabled:opacity-50';
const INPUT = 'w-full rounded-md border border-border bg-canvas px-2 py-1.5 text-sm text-ink placeholder:text-ink-3';
const REFRESH_THROTTLE_MS = 1000;

export function JobDrawer({ jobId, projectId, jobsUpdated, dataRevision, tailoredSaveKey, conversationSeq, interviewSeq, unreadCount, onClose, onViewed, onConversationRead, onNotice, onProfileRef, onDiscuss, onOpenInterview, onOpenReview, onOpenTailored, onWriteTicket, onShowTickets, onOpenSettings }: JobDrawerProps) {
  const { t } = useTranslation();
  const [job, setJob] = useState<JobDetail | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const callbacks = useRef({ onClose, onViewed });
  callbacks.current = { onClose, onViewed };
  const requestGenerationRef = useRef(0);
  const seenJobsSeqRef = useRef(jobsUpdated?.seq ?? null);
  const seenDataRevisionRef = useRef(dataRevision);
  const seenTailoredSaveKeyRef = useRef(tailoredSaveKey);
  const seenInterviewSeqRef = useRef(interviewSeq);
  const lastEventRefreshRef = useRef(0);

  /** 初始加载、事件刷新和候选写入共用一个请求代次，迟到响应不得覆盖新岗位。 */
  const load = useCallback(
    async (initial: boolean) => {
      const generation = ++requestGenerationRef.current;
      if (initial) {
        setJob(null);
        setError(null);
        setLoading(true);
      }
      try {
        const detail = await api.jobs.get(jobId, projectId ?? undefined);
        if (generation !== requestGenerationRef.current) return;
        setJob(detail);
        setError(null);
        setLoading(false);
        callbacks.current.onViewed(jobId);
      } catch (e) {
        if (generation !== requestGenerationRef.current || !initial) return;
        setError(errorMessage(e));
        setLoading(false);
      }
    },
    [jobId, projectId],
  );
  const refresh = useCallback(() => load(false), [load]);

  useEffect(() => {
    void load(true);
    return () => {
      requestGenerationRef.current += 1;
    };
  }, [load]);

  // 换岗位 / 方向时以当前事件为基线；本次初始请求已经覆盖这些变更。
  useEffect(() => {
    seenJobsSeqRef.current = jobsUpdated?.seq ?? null;
    seenDataRevisionRef.current = dataRevision;
    seenTailoredSaveKeyRef.current = tailoredSaveKey;
    seenInterviewSeqRef.current = interviewSeq;
  }, [jobId, projectId]);

  // Agent 评估 / 候选写入 / 重评后刷新已打开详情；连续事件采用尾沿节流。
  useEffect(() => {
    const event = jobsUpdated;
    if (event === null || event.seq === seenJobsSeqRef.current) return undefined;
    seenJobsSeqRef.current = event.seq;
    const delay = Math.max(0, REFRESH_THROTTLE_MS - (Date.now() - lastEventRefreshRef.current));
    const timer = window.setTimeout(() => {
      lastEventRefreshRef.current = Date.now();
      void refresh();
    }, delay);
    return () => window.clearTimeout(timer);
  }, [jobsUpdated, refresh]);

  // 服务端无法保证补偿完整时，不猜测漏了哪条事件，直接重读权威详情。
  useEffect(() => {
    if (dataRevision === seenDataRevisionRef.current) return;
    seenDataRevisionRef.current = dataRevision;
    void refresh();
  }, [dataRevision, refresh]);

  // Agent 保存当前岗位的定制简历不经过 jobs.updated；按成功工具调用刷新关联区。
  useEffect(() => {
    if (tailoredSaveKey === seenTailoredSaveKeyRef.current) return;
    seenTailoredSaveKeyRef.current = tailoredSaveKey;
    void refresh();
  }, [tailoredSaveKey, refresh]);

  // 这场岗位的面试有变化（创建 / 完成 / 中止，M5 `interview.update`）→ 重拉「模拟面试记录」小节
  useEffect(() => {
    if (interviewSeq === seenInterviewSeqRef.current) return;
    seenInterviewSeqRef.current = interviewSeq;
    void refresh();
  }, [interviewSeq, refresh]);

  // Esc 关闭（对话框打开时让给它处理，避免一次 Esc 同时关两层）
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !document.querySelector('[aria-modal="true"]')) callbacks.current.onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  const location = job ? locationText(job) : '';

  return (
    <aside className="flex w-full max-w-[560px] shrink-0 flex-col border-l border-border bg-panel">
      <div className="flex items-start gap-3 border-b border-border px-5 py-4">
        <div className="min-w-0 flex-1">
          {loading ? <div className="text-sm text-ink-3">{t('common.loading')}</div> : null}
          {job ? (
            <>
              <h2 className="truncate text-base font-semibold text-ink" title={job.title}>
                {job.title}
              </h2>
              <div className="mt-1 truncate text-sm text-ink-2">
                {job.company}
                {location ? ` · ${location}` : ''}
              </div>
            </>
          ) : null}
        </div>
        <button type="button" onClick={onClose} className="rounded p-1 text-ink-3 hover:bg-hover hover:text-ink" title={t('common.close')}>
          <X className="h-4 w-4" />
        </button>
      </div>
      <div className="min-h-0 flex-1 space-y-5 overflow-y-auto px-5 py-4">
        {error ? <div className="rounded-lg border border-bad/40 bg-bad-soft px-3 py-2 text-sm text-bad">{t('jobs.drawer.loadFailed', { message: error })}</div> : null}
        {job ? <DrawerBody job={job} projectId={projectId} onChanged={refresh} onNotice={onNotice} onProfileRef={onProfileRef} onDiscuss={onDiscuss} onOpenInterview={onOpenInterview} onOpenReview={onOpenReview} onOpenTailored={onOpenTailored} conversationSeq={conversationSeq} unreadCount={unreadCount} onConversationRead={() => onConversationRead(jobId)} onWriteTicket={onWriteTicket} onShowTickets={onShowTickets} onOpenSettings={onOpenSettings} /> : null}
      </div>
    </aside>
  );
}

interface DrawerBodyProps {
  job: JobDetail;
  projectId: number | null;
  /** 候选写入后重拉详情。 */
  onChanged: () => Promise<void>;
  onNotice: (message: string) => void;
  onProfileRef?: (id: number) => void;
  /** 「与 Agent 讨论」/「生成定制简历」/「让 Agent 起草」/「模拟面试」→ 固定到对话。 */
  onDiscuss: (job: JobBrief, draft?: string) => void;
  /** 「模拟面试记录」小节 → 面试页。 */
  onOpenInterview: (interviewId: number) => void;
  /** 「建议审阅」。 */
  onOpenReview: (jobId: number) => void;
  /** 「定制简历」小节里点开一份。 */
  onOpenTailored: (resumeId: number) => void;
  /** 当前岗位最近一次 `conversation.update` 的 seq；变化时重拉会话。 */
  conversationSeq: number;
  /** 当前岗位的 HR 未读消息数（M6）：沟通小节读到详情后清零。 */
  unreadCount: number;
  /** 沟通小节成功读到会话详情（服务端已标记已读）。 */
  onConversationRead: () => void;
  onWriteTicket: (ticketId: string, args: UiWriteArgs) => void;
  onShowTickets: () => void;
  onOpenSettings: () => void;
}

function DrawerBody({ job, projectId, onChanged, onNotice, onProfileRef, onDiscuss, onOpenInterview, onOpenReview, onOpenTailored, conversationSeq, unreadCount, onConversationRead, onWriteTicket, onShowTickets, onOpenSettings }: DrawerBodyProps) {
  const { t } = useTranslation();
  const reasons = job.coarse_reasons;
  const brand = brandText(job.brand);
  const external = job.url.startsWith('https://') ? job.url : null;
  // 换岗位时候选区 / 沟通区的本地状态随之重置；两处是同级兄弟节点，key 要互不相同
  const bodyKey = job.id;

  return (
    <>
      <dl className="grid grid-cols-2 gap-x-4 gap-y-3 text-sm">
        <Field label={t('jobs.col.salary')} value={job.salary_text || '—'} emphasis />
        <Field label={t('jobs.drawer.live')} value={t(`jobs.live.${job.live_status}`, { defaultValue: job.live_status })} />
        <Field label={t('jobs.col.location')} value={locationText(job) || '—'} />
        <Field label={t('jobs.col.requirement')} value={[job.experience, job.degree].filter(Boolean).join(' · ') || '—'} />
        <Field label={t('jobs.drawer.firstSeen')} value={formatTime(job.first_seen_at)} />
        <Field label={t('jobs.drawer.lastSeen')} value={formatTime(job.last_seen_at)} />
      </dl>

      <section>
        <h3 className="text-sm font-semibold text-ink">{t('jobs.drawer.score')}</h3>
        {job.coarse_score === null ? (
          <p className="mt-2 text-sm text-ink-3">{t('jobs.unscored')}</p>
        ) : (
          <div className="mt-2 rounded-lg border border-border bg-canvas p-3">
            <div className="flex flex-wrap items-center gap-2">
              <span className="text-2xl font-semibold text-ink">{formatScore(job.coarse_score)}</span>
              <span className="text-sm text-ink-3">/ 5</span>
              {job.fit_level ? (
                <span className={`rounded-full px-2 py-0.5 text-xs font-medium ${scoreTone(job.fit_level)}`}>{t(`jobs.fit.${job.fit_level}`, { defaultValue: job.fit_level })}</span>
              ) : null}
              {job.coarse_confidence ? (
                <span className="text-xs text-ink-3">
                  {t('jobs.drawer.confidence')} {t(`jobs.drawer.confidence_${job.coarse_confidence}`, { defaultValue: job.coarse_confidence })}
                </span>
              ) : null}
            </div>
            {reasons ? <Reasoning reasons={reasons} job={job} /> : null}
          </div>
        )}
      </section>

      <section>
        <h3 className={SECTION}>{t('jobs.drawer.assessment')}</h3>
        {job.agent_assessment ? (
          <AssessmentCard assessment={job.agent_assessment} onProfileRef={onProfileRef} />
        ) : (
          <p className="mt-2 text-sm text-ink-3">{t('jobs.assessment.empty')}</p>
        )}
      </section>

      <CandidateSection key={`candidate-${bodyKey}`} job={job} projectId={projectId} onChanged={onChanged} onNotice={onNotice} />

      <AgentSection job={job} onDiscuss={onDiscuss} onOpenReview={onOpenReview} />

      <ConversationSection
        key={`conversation-${bodyKey}`}
        job={job}
        projectId={projectId}
        conversationSeq={conversationSeq}
        unreadCount={unreadCount}
        onConversationRead={onConversationRead}
        onNotice={onNotice}
        onDiscuss={onDiscuss}
        onWriteTicket={onWriteTicket}
        onShowTickets={onShowTickets}
        onOpenSettings={onOpenSettings}
      />

      <TailoredSection job={job} onOpenTailored={onOpenTailored} />

      <InterviewSection job={job} onOpenInterview={onOpenInterview} />

      <section>
        <h3 className={SECTION}>{t('jobs.drawer.company')}</h3>
        <p className="mt-2 text-sm text-ink-2">{brand || '—'}</p>
        {job.hr?.name || job.hr?.title ? (
          <p className="mt-1 text-sm text-ink-2">
            {t('jobs.drawer.hr')}：{[job.hr.name, job.hr.title].filter(Boolean).join(' · ')}
          </p>
        ) : null}
      </section>

      <section>
        <h3 className="text-sm font-semibold text-ink">{t('jobs.drawer.jd')}</h3>
        <pre className="mt-2 whitespace-pre-wrap break-words font-sans text-sm leading-6 text-ink-2">{job.description || '—'}</pre>
      </section>

      {job.welfare.length ? (
        <section>
          <h3 className="text-sm font-semibold text-ink">{t('jobs.drawer.welfare')}</h3>
          <div className="mt-2 flex flex-wrap gap-1.5">
            {job.welfare.map((item) => (
              <span key={item} className={CHIP}>
                {item}
              </span>
            ))}
          </div>
        </section>
      ) : null}

      {external ? (
        <a
          href={external}
          target="_blank"
          rel="noreferrer"
          className="inline-flex items-center gap-1 text-sm text-accent hover:text-accent-hover"
        >
          <ExternalLink className="h-3.5 w-3.5" />
          {t('jobs.drawer.viewOnBoss')}
        </a>
      ) : null}
    </>
  );
}

/** Agent 评估（PRD F-05-01 / F-05-04）：结论徽标 · 模型 · 时间；理由 / 已覆盖档案项（可点击定位）/ 待确认 / 缺口 / 风险。 */
function AssessmentCard({ assessment, onProfileRef }: { assessment: AgentAssessment; onProfileRef?: (id: number) => void }) {
  const { t } = useTranslation();
  const verdict = assessment.verdict;
  return (
    <div className="mt-2 rounded-lg border border-border bg-canvas p-3">
      <div className="flex flex-wrap items-center gap-2">
        <span className={`rounded-full px-2 py-0.5 text-xs font-medium ${VERDICT_TONE[verdict] ?? 'bg-canvas text-ink-3 border border-border'}`}>
          {t(`jobs.assessment.verdict.${verdict}`, { defaultValue: verdict })}
        </span>
        {assessment.model ? <span className="truncate text-xs text-ink-3">· {assessment.model}</span> : null}
        <span className="ml-auto text-xs text-ink-3">{formatTime(assessment.assessed_at)}</span>
      </div>
      <AssessmentList label={t('jobs.assessment.reasons')} items={assessment.reasons} />
      {assessment.covered.length ? (
        <div className="mt-2">
          <div className="text-xs text-ink-3">{t('jobs.assessment.covered')}</div>
          <div className="mt-1 flex flex-wrap gap-1">
            {assessment.covered.map((ref, index) => {
              // 引用是字符串：只有严格的 `[P-n]` 才可点击（项已被合并 / 删除时由档案页提示）
              const id = parseProfileRef(ref);
              return onProfileRef && id !== null ? (
                <button
                  key={`${ref}-${index}`}
                  type="button"
                  onClick={() => onProfileRef(id)}
                  title={t('resume.focus.locate')}
                  className="rounded font-mono text-xs text-accent hover:bg-accent-soft hover:text-accent-hover"
                >
                  {ref}
                </button>
              ) : (
                <span key={`${ref}-${index}`} className="font-mono text-xs text-accent">
                  {ref}
                </span>
              );
            })}
          </div>
        </div>
      ) : null}
      <AssessmentList label={t('jobs.assessment.toConfirm')} items={assessment.to_confirm} />
      <AssessmentList label={t('jobs.assessment.gaps')} items={assessment.gaps} tone="text-warn" />
      <AssessmentList label={t('jobs.assessment.risks')} items={assessment.risks} tone="text-bad" />
    </div>
  );
}

function AssessmentList({ label, items, tone = 'text-ink-2' }: { label: string; items: string[]; tone?: string }) {
  if (!items.length) return null;
  return (
    <div className="mt-2">
      <div className="text-xs text-ink-3">{label}</div>
      <ul className={`mt-0.5 list-disc space-y-0.5 pl-5 text-sm ${tone}`}>
        {items.map((item) => (
          <li key={item}>{item}</li>
        ))}
      </ul>
    </div>
  );
}

/** 候选区（PRD F-05-03）：未加入 → 「加入候选」；已加入 → 可达状态下拉 + 备注 + 「移出候选」；终态只能移出。 */
function CandidateSection({ job, projectId, onChanged, onNotice }: Pick<DrawerBodyProps, 'job' | 'projectId' | 'onChanged' | 'onNotice'>) {
  const { t } = useTranslation();
  const candidate = job.related.candidate;
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // null = 未编辑；候选记录变化（写入成功 / 他处更新）时丢弃草稿
  const [noteDraft, setNoteDraft] = useState<string | null>(null);
  const candidateSignature = candidate ? `${candidate.status}|${candidate.note ?? ''}|${candidate.updated_at}` : '';
  useEffect(() => {
    setNoteDraft(null);
  }, [candidateSignature]);

  const write = async (done: string, action: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await action();
      onNotice(done);
      await onChanged();
    } catch (e) {
      setError(t('jobs.candidate.failed', { message: errorMessage(e) }));
    } finally {
      setBusy(false);
    }
  };

  const add = () => void write(t('jobs.candidate.added'), () => api.jobs.setCandidate(job.id, { status: 'new' }, projectId ?? undefined));
  const changeStatus = (status: string) => {
    if (!candidate || status === candidate.status) return;
    void write(t('jobs.candidate.updated'), () => api.jobs.setCandidate(job.id, { status }, projectId ?? undefined));
  };
  const saveNote = () => {
    if (!candidate || noteDraft === null) return;
    const normalized = normalizeNote(noteDraft);
    if ('invalid' in normalized) {
      setError(t(`jobs.candidate.noteInvalid.${normalized.invalid}`));
      return;
    }
    // 空串 = 清空（服务端省略 note 才是「保持不变」）
    void write(t('jobs.candidate.updated'), () => api.jobs.setCandidate(job.id, { status: candidate.status, note: normalized.note ?? '' }, projectId ?? undefined));
  };
  const remove = () => void write(t('jobs.candidate.removed'), () => api.jobs.removeCandidate(job.id, projectId ?? undefined));

  const noteValue = noteDraft ?? candidate?.note ?? '';
  const draft = noteDraft === null ? null : normalizeNote(noteDraft);
  const draftInvalid = draft !== null && 'invalid' in draft ? draft.invalid : null;
  const noteDirty = draft !== null && !('invalid' in draft) && draft.note !== (candidate?.note ?? null);

  return (
    <section>
      <h3 className={SECTION}>{t('jobs.drawer.candidate')}</h3>
      {error ? <div className="mt-2 rounded-md border border-bad/40 bg-bad-soft px-3 py-2 text-xs text-bad">{error}</div> : null}
      {!candidate ? (
        <button type="button" disabled={busy} onClick={add} className={`${BUTTON} mt-2`}>
          {busy ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <UserPlus className="h-3.5 w-3.5" />}
          {t('jobs.candidate.add')}
        </button>
      ) : (
        <div className="mt-2 space-y-3 rounded-lg border border-border bg-canvas p-3">
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-xs text-ink-3">{t('jobs.candidate.statusLabel')}</span>
            <span className={`rounded-full px-2 py-0.5 text-xs font-medium ${CANDIDATE_TONE[candidate.status] ?? 'bg-canvas text-ink-3 border border-border'}`}>
              {t(statusLabelKey(candidate.status), { defaultValue: candidate.status })}
            </span>
            <select
              value={candidate.status}
              disabled={busy || isTerminal(candidate.status)}
              onChange={(event) => changeStatus(event.target.value)}
              className={`${SELECT} ml-auto`}
              aria-label={t('jobs.candidate.statusLabel')}
            >
              <option value={candidate.status}>{t(statusLabelKey(candidate.status), { defaultValue: candidate.status })}</option>
              {reachable(candidate.status).map((status) => (
                <option key={status} value={status}>
                  {t(statusLabelKey(status))}
                </option>
              ))}
            </select>
          </div>
          {isTerminal(candidate.status) ? <div className="text-xs text-ink-3">{t('jobs.candidate.terminal')}</div> : null}
          <div>
            <div className="text-xs text-ink-3">{t('jobs.candidate.note')}</div>
            <input
              value={noteValue}
              maxLength={NOTE_MAX_CHARS}
              onChange={(event) => setNoteDraft(event.target.value)}
              placeholder={t('jobs.candidate.notePlaceholder')}
              className={`${INPUT} mt-1`}
            />
            {draftInvalid ? <div className="mt-1 text-xs text-bad">{t(`jobs.candidate.noteInvalid.${draftInvalid}`)}</div> : null}
            <div className="mt-1.5 flex items-center gap-1.5">
              <button type="button" disabled={busy || !noteDirty} onClick={saveNote} className={BUTTON}>
                {t('jobs.candidate.saveNote')}
              </button>
              {noteDraft !== null ? (
                <button type="button" disabled={busy} onClick={() => setNoteDraft(null)} className={BUTTON}>
                  {t('common.cancel')}
                </button>
              ) : null}
            </div>
          </div>
          <div className="flex items-center justify-between gap-2">
            <span className="text-xs text-ink-3">{t('jobs.candidate.updatedAt', { time: formatTime(candidate.updated_at) })}</span>
            <button
              type="button"
              disabled={busy}
              onClick={remove}
              className={`${BUTTON} border-bad/40 text-bad hover:bg-bad-soft hover:text-bad`}
            >
              {busy ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : null}
              {t('jobs.candidate.remove')}
            </button>
          </div>
        </div>
      )}
    </section>
  );
}

/** Agent 入口（F-04-08 / F-07-01 / F-08）：固定岗位去对话、预填 tailor-resume 命令、模拟面试配置弹窗、跳到建议审阅；跳转由 App 处理。 */
function AgentSection({ job, onDiscuss, onOpenReview }: Pick<DrawerBodyProps, 'job' | 'onDiscuss' | 'onOpenReview'>) {
  const { t } = useTranslation();
  const [interviewOpen, setInterviewOpen] = useState(false);
  const brief: JobBrief = { id: job.id, title: job.title, company: job.company, city: job.city, salary_text: job.salary_text };
  return (
    <section>
      <h3 className={SECTION}>{t('jobs.drawer.agent')}</h3>
      <div className="mt-2 flex flex-wrap gap-1.5">
        <button type="button" onClick={() => onDiscuss(brief)} className={BUTTON}>
          <MessageSquare className="h-3.5 w-3.5" />
          {t('jobs.drawer.discuss')}
        </button>
        <button type="button" onClick={() => onDiscuss(brief, t('jobs.drawer.tailorPrompt'))} className={BUTTON}>
          <Sparkles className="h-3.5 w-3.5" />
          {t('jobs.drawer.tailor')}
        </button>
        <button type="button" onClick={() => setInterviewOpen(true)} className={BUTTON}>
          <CalendarDays className="h-3.5 w-3.5" />
          {t('jobs.drawer.interview')}
        </button>
        <button type="button" onClick={() => onOpenReview(job.id)} className={BUTTON}>
          <FileText className="h-3.5 w-3.5" />
          {t('jobs.drawer.review')}
        </button>
      </div>
      <p className="mt-1.5 text-xs text-ink-3">{t('jobs.drawer.tailorHint')}</p>
      <p className="mt-1 text-xs text-ink-3">{t('jobs.drawer.interviewHint')}</p>
      {interviewOpen ? (
        <InterviewConfigModal
          job={brief}
          onClose={() => setInterviewOpen(false)}
          onStart={(draft) => {
            setInterviewOpen(false);
            onDiscuss(brief, draft);
          }}
        />
      ) : null}
    </section>
  );
}

/** 「模拟面试记录」小节（M5）：该岗位的面试（最近的在前），点击到面试页看报告 / 记录。 */
function InterviewSection({ job, onOpenInterview }: Pick<DrawerBodyProps, 'job' | 'onOpenInterview'>) {
  const { t } = useTranslation();
  const interviews = job.related.interviews;
  return (
    <section>
      <h3 className={SECTION}>{t('jobs.drawer.interviews')}</h3>
      {interviews.length === 0 ? (
        <p className="mt-2 text-sm text-ink-3">{t('jobs.drawer.interviewsEmpty')}</p>
      ) : (
        <ul className="mt-2 space-y-1">
          {interviews.map((interview) => (
            <li key={interview.id}>
              <button type="button" onClick={() => onOpenInterview(interview.id)} className="w-full rounded-md border border-border bg-canvas px-2.5 py-1.5 text-left hover:bg-hover app-no-drag">
                <span className="flex items-center gap-1.5 text-xs text-ink">
                  <span className={`rounded-full px-1.5 font-medium ${INTERVIEW_TONE[interview.status] ?? 'bg-canvas text-ink-3 border border-border'}`}>{interviewStatusLabel(interview.status, t)}</span>
                  <span className="truncate">{interviewModeLabel(interview.mode, t)}</span>
                  {interview.total_score !== null ? <span className="shrink-0 text-accent">{t('jobs.drawer.interviewScore', { score: interview.total_score })}</span> : null}
                </span>
                <span className="text-xs text-ink-3">
                  {t('jobs.drawer.interviewItem', { asked: interview.asked, target: interview.question_target ?? '—', time: formatTime(interview.started_at) })}
                </span>
              </button>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

/** 「定制简历」小节：该岗位已生成的定制简历（最近的在前），点击进入编辑器。 */
function TailoredSection({ job, onOpenTailored }: Pick<DrawerBodyProps, 'job' | 'onOpenTailored'>) {
  const { t } = useTranslation();
  const resumes = job.related.resumes;
  return (
    <section>
      <h3 className={SECTION}>{t('jobs.drawer.tailored')}</h3>
      {resumes.length === 0 ? (
        <p className="mt-2 text-sm text-ink-3">{t('jobs.drawer.tailoredEmpty')}</p>
      ) : (
        <ul className="mt-2 space-y-1">
          {resumes.map((resume) => (
            <li key={resume.id}>
              <button
                type="button"
                onClick={() => onOpenTailored(resume.id)}
                className="w-full rounded-md border border-border bg-canvas px-2.5 py-1.5 text-left hover:bg-hover app-no-drag"
              >
                <span className="block truncate text-xs text-ink">{resume.file_name}</span>
                <span className="text-xs text-ink-3">
                  {t('resume.tailored.revision', { n: resume.revision })} · {t('resume.tailored.blocks', { n: resume.block_count })} · {formatTime(resume.updated_at)}
                </span>
              </button>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

/** 失败文本：服务端消息 +（有专门提示时）一句「怎么办」；熔断 / 登录态 / ChromeDriver 类错误可去设置页处理。 */
function writeFailure(error: unknown, t: (key: string, options?: Record<string, unknown>) => string): { text: string; settings: boolean } {
  const message = errorMessage(error);
  const code = error instanceof ApiError ? error.code : '';
  const hint = code ? writeErrorKey(code) : null;
  return { text: hint ? `${message}（${t(hint)}）` : message, settings: code ? needsSettings(code) : false };
}

/** 「与 HR 沟通」（M4，PRD F-10-01…08）：该岗位的脱敏会话（时间 · 方向 · 送达状态）+ 发送默认招呼 / 换微信 / 让 Agent 起草 / 刷新对话。
 * 平台写经 REST 预览出票 → 对话页确认卡片批准 → 界面执行（ADR-015）；预览阶段就判定目标已达成（已打过招呼等）时不出票，只提示并重拉。
 * 未读（M6，PRD F-06）：标题旁显示列表给的未读数；这里的读取 / 刷新都是 REST 读，服务端随之标记已读，成功后通知列表清零。 */
function ConversationSection({ job, projectId, conversationSeq, unreadCount, onConversationRead, onNotice, onDiscuss, onWriteTicket, onShowTickets, onOpenSettings }: Pick<DrawerBodyProps, 'job' | 'projectId' | 'conversationSeq' | 'unreadCount' | 'onConversationRead' | 'onNotice' | 'onDiscuss' | 'onWriteTicket' | 'onShowTickets' | 'onOpenSettings'>) {
  const { t } = useTranslation();
  const [conversation, setConversation] = useState<ConversationDetail | null>(null);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState<{ text: string; settings: boolean } | null>(null);
  const [busy, setBusy] = useState<'sync' | WritePathAction | null>(null);
  // '' = 不传 channel，由服务端按动作取缺省（招呼 / 换微信 page，消息 mqtt）
  const [channel, setChannel] = useState<'' | 'page' | 'mqtt'>('');
  const requestGenerationRef = useRef(0);
  const seenSeqRef = useRef(conversationSeq);
  // 回调每次渲染都是新函数：经 ref 调用，load 的依赖保持稳定
  const onReadRef = useRef(onConversationRead);
  onReadRef.current = onConversationRead;

  const load = useCallback(
    async (initial: boolean) => {
      const generation = ++requestGenerationRef.current;
      if (initial) {
        setConversation(null);
        setError(null);
        setLoaded(false);
      }
      try {
        const detail = await api.conversations.byJob(job.id, projectId ?? undefined);
        if (generation !== requestGenerationRef.current) return;
        setConversation(detail);
        setError(null);
        setLoaded(true);
        onReadRef.current();
      } catch (e) {
        if (generation !== requestGenerationRef.current) return;
        setError(writeFailure(e, t));
        setLoaded(true);
      }
    },
    [job.id, projectId, t],
  );

  useEffect(() => {
    // 换岗位 / 方向时以当前事件为基线；本次初始请求已经覆盖此前的会话变更
    seenSeqRef.current = conversationSeq;
    void load(true);
    return () => {
      requestGenerationRef.current += 1;
    };
  }, [load]);

  // 平台写落库 / 刷新对话后服务端发 conversation.update（按岗位计 seq）→ 重拉本地会话
  useEffect(() => {
    if (conversationSeq === seenSeqRef.current) return;
    seenSeqRef.current = conversationSeq;
    void load(false);
  }, [conversationSeq, load]);

  const sync = async () => {
    if (busy) return;
    setBusy('sync');
    setError(null);
    try {
      const detail = await api.conversations.syncJob(job.id, projectId ?? undefined);
      setConversation(detail);
      setLoaded(true);
      onReadRef.current();
      onNotice(t('jobs.drawer.conversationSynced'));
    } catch (e) {
      setError(writeFailure(e, t));
    } finally {
      setBusy(null);
    }
  };

  const preview = async (kind: WritePathAction) => {
    if (busy) return;
    setBusy(kind);
    setError(null);
    try {
      const body: WritePreviewBody = channel === '' ? {} : { channel };
      const result = await api.messaging.preview(kind, job.id, body, projectId ?? undefined);
      if (result.requires_confirmation) {
        const args = uiWriteArgsFromPreview(WRITE_ACTION_BY_PATH[kind], job.id, result.preview);
        if (args) onWriteTicket(result.confirmation_id, args);
        onNotice(t('jobs.drawer.ticketCreated'));
        onShowTickets();
        return;
      }
      onNotice(t('jobs.drawer.writeDone', { status: t(outcomeLabelKey(result.outcome.status), { defaultValue: result.outcome.status }) }));
      await load(false);
    } catch (e) {
      setError(writeFailure(e, t));
    } finally {
      setBusy(null);
    }
  };

  const brief: JobBrief = { id: job.id, title: job.title, company: job.company, city: job.city, salary_text: job.salary_text };
  const exchange = conversation?.wechat_exchange_state ?? null;
  const greeted = loaded && conversation !== null && conversation.greeting_sent_at !== null;
  const exchanged = exchange === 'exchange_verified' || exchange === 'already_exchanged';

  return (
    <section>
      <h3 className={`${SECTION} flex items-center gap-2`}>
        {t('jobs.drawer.conversation')}
        {unreadCount > 0 ? (
          <span className={`rounded-full px-2 py-0.5 text-xs font-medium ${TONE_BADGE.warn}`} title={t('jobs.unreadHint')}>
            {t('jobs.unreadBadge', { n: unreadCount })}
          </span>
        ) : null}
      </h3>
      {error ? (
        <div className="mt-2 rounded-md border border-bad/40 bg-bad-soft px-3 py-2 text-xs text-bad">
          {t('jobs.drawer.conversationFailed', { message: error.text })}
          {error.settings ? (
            <button type="button" onClick={onOpenSettings} className="ml-2 underline hover:text-ink">
              {t('breaker.goToSettings')}
            </button>
          ) : null}
        </div>
      ) : null}
      <div className="mt-2 rounded-lg border border-border bg-canvas p-3">
        {!loaded ? (
          <div className="text-xs text-ink-3">{t('common.loading')}</div>
        ) : conversation === null ? (
          <p className="text-xs text-ink-3">{t('jobs.drawer.conversationEmpty')}</p>
        ) : (
          <>
            <div className="flex flex-wrap items-center gap-1.5 text-xs">
              {conversation.hr_name || conversation.hr_title ? <span className="font-medium text-ink">{[conversation.hr_name, conversation.hr_title].filter(Boolean).join(' · ')}</span> : null}
              <span className={`rounded-full px-2 py-0.5 font-medium ${TONE_BADGE[greeted ? 'ok' : 'muted']}`}>
                {greeted ? t('jobs.drawer.greetedAt', { time: formatTime(conversation.greeting_sent_at) }) : t('jobs.drawer.notGreeted')}
              </span>
              <span className={`rounded-full px-2 py-0.5 font-medium ${TONE_BADGE[exchangeTone(exchange)]}`}>{t(exchangeLabelKey(exchange))}</span>
              <button type="button" disabled={busy !== null} onClick={() => void sync()} className={`${BUTTON} ml-auto`}>
                {busy === 'sync' ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <RefreshCw className="h-3.5 w-3.5" />}
                {t('jobs.drawer.conversationRefresh')}
              </button>
            </div>
            {conversation.messages.length === 0 ? (
              <p className="mt-2 text-xs text-ink-3">{t('jobs.drawer.conversationNoMessages')}</p>
            ) : (
              <ul className="mt-2 max-h-64 space-y-1.5 overflow-y-auto">
                {conversation.messages.map((message) => {
                  const mine = message.direction === 'outgoing';
                  return (
                    <li key={message.id} className={`rounded-md px-2.5 py-1.5 ${mine ? 'bg-accent-soft/60' : 'bg-raised'}`}>
                      <div className="flex flex-wrap items-center gap-1.5 text-xs text-ink-3">
                        <span>{t(mine ? 'jobs.drawer.me' : 'jobs.drawer.hr')}</span>
                        <span>{formatTime(message.sent_at)}</span>
                        {mine ? <span className={`rounded-full px-1.5 font-medium ${TONE_BADGE[deliveryTone(message.delivery_state)]}`}>{t(deliveryLabelKey(message.delivery_state))}</span> : null}
                      </div>
                      <div className="mt-0.5 whitespace-pre-wrap break-words text-sm text-ink">{message.content}</div>
                    </li>
                  );
                })}
              </ul>
            )}
            <p className="mt-2 text-xs text-ink-3">{t('jobs.drawer.conversationMasked')}</p>
          </>
        )}
      </div>
      <div className="mt-2 flex flex-wrap items-center gap-1.5">
        <select value={channel} disabled={busy !== null} onChange={(event) => setChannel(event.target.value as '' | 'page' | 'mqtt')} aria-label={t('jobs.drawer.greetingChannel')} className={SELECT}>
          <option value="">{t('jobs.drawer.channelDefault')}</option>
          <option value="page">{t('write.channel.page')}</option>
          <option value="mqtt">{t('write.channel.mqtt')}</option>
        </select>
        <button type="button" disabled={busy !== null || greeted} onClick={() => void preview('greeting')} className={BUTTON} title={greeted ? t('jobs.drawer.greetedAt', { time: formatTime(conversation?.greeting_sent_at) }) : undefined}>
          {busy === 'greeting' ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <Send className="h-3.5 w-3.5" />}
          {t('jobs.drawer.greeting')}
        </button>
        <button type="button" disabled={busy !== null || exchanged} onClick={() => void preview('wechat')} className={BUTTON}>
          {busy === 'wechat' ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <ArrowLeftRight className="h-3.5 w-3.5" />}
          {t('jobs.drawer.wechat')}
        </button>
        <button type="button" onClick={() => onDiscuss(brief, t('jobs.drawer.conversationDraftPrompt'))} className={BUTTON}>
          <Sparkles className="h-3.5 w-3.5" />
          {t('jobs.drawer.conversationDraft')}
        </button>
      </div>
      <p className="mt-1.5 text-xs text-ink-3">{t('jobs.drawer.conversationHint')}</p>
    </section>
  );
}

/** 粗评分解释（AC-02-4：每条岗位都有评分 + 原因 + 置信度）：理由列表、命中 / 未提及词条、三项门槛。 */
function Reasoning({ reasons, job }: { reasons: CoarseReasons; job: JobDetail }) {
  const { t } = useTranslation();
  const gates: { key: string; value: string | null | undefined; text: string }[] = [
    { key: 'salary', value: reasons.salary, text: job.salary_text || '—' },
    { key: 'experience', value: reasons.experience, text: job.experience || '—' },
    { key: 'education', value: reasons.education, text: job.degree || '—' },
  ];

  return (
    <div className="mt-3 space-y-3 text-sm">
      {reasons.coverage !== null && reasons.coverage !== undefined ? (
        <div className="text-xs text-ink-3">
          {t('jobs.drawer.coverage')} {formatCoverage(reasons.coverage)}
        </div>
      ) : null}
      {reasons.reasons?.length ? (
        <ul className="list-disc space-y-0.5 pl-5 text-ink-2">
          {reasons.reasons.map((reason) => (
            <li key={reason}>{reason}</li>
          ))}
        </ul>
      ) : null}
      {reasons.matched_terms?.length ? (
        <div className="flex flex-wrap items-center gap-1.5">
          <span className="text-xs text-ink-3">{t('jobs.drawer.matched')}</span>
          {reasons.matched_terms.map((term) => (
            <span key={term} className="rounded-full bg-ok-soft px-2 py-0.5 text-xs text-ok">
              {term}
            </span>
          ))}
        </div>
      ) : null}
      {reasons.missing_terms?.length ? (
        <div className="flex flex-wrap items-center gap-1.5">
          <span className="text-xs text-ink-3">{t('jobs.drawer.missing')}</span>
          {reasons.missing_terms.map((term) => (
            <span key={term} className="rounded-full bg-warn-soft px-2 py-0.5 text-xs text-warn">
              {term}
            </span>
          ))}
        </div>
      ) : null}
      <div className="grid grid-cols-[auto_1fr] items-center gap-x-3 gap-y-1.5">
        {gates.flatMap((gate) => {
          const key = gateKey(gate.value);
          return [
            <span key={`${gate.key}-label`} className="text-xs text-ink-3">
              {t(`jobs.drawer.${gate.key}`)}
            </span>,
            <span key={`${gate.key}-value`} className="flex items-center gap-2">
              <span className={`rounded-full px-2 py-0.5 text-xs font-medium ${GATE_TONE[key]}`}>{t(`jobs.drawer.gate.${key}`)}</span>
              <span className="text-ink-2">{gate.text}</span>
            </span>,
          ];
        })}
      </div>
    </div>
  );
}

function Field({ label, value, emphasis = false }: { label: string; value: string; emphasis?: boolean }) {
  return (
    <div className="min-w-0">
      <dt className="text-xs text-ink-3">{label}</dt>
      <dd className={`mt-0.5 truncate ${emphasis ? 'font-semibold text-accent' : 'text-ink'}`} title={value}>
        {value}
      </dd>
    </div>
  );
}
