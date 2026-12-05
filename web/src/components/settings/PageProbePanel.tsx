// 只读页面探针面板（M4 开发期，ARCH §9.7）：仅开发构建渲染——后端只在 dev 构建注册 POST /api/dev/page-probe（打包版 404）。
// 用当前方向的真实登录态把页面脚本的只读步骤跑一遍，报告候选选择器命中数，用来固化附录 D 里标 ✱ 的选择器。
// 探针绝不点击「立即沟通 / 发送 / 换微信」、绝不发送任何内容；唯一可能的点击是岗位卡片（打开详情面板，可取消勾选），
// 且只在按 encrypt_job_id 精确命中时。报告不含 Cookie 与消息正文（会话文本只报长度），可整段复制回传。

import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Check, Copy, LoaderCircle, Play } from 'lucide-react';
import { api, errorMessage } from '../../api';
import { PROBE_FLOWS, failedStepCount, probeBody, probeStepStatus, skippedReason } from '../../dev/probe';
import { TONE_BADGE } from '../../messaging/write';
import type { JobCard, LoginStateView, PageProbeReport, ProbeFlow } from '../../types';
import { formatTime, prettyJson } from '../../util';

const BUTTON = 'inline-flex items-center gap-1 rounded-md border border-border bg-panel px-2.5 py-1 text-xs font-medium text-ink-2 hover:bg-hover disabled:cursor-not-allowed disabled:opacity-50';
const INPUT = 'rounded-md border border-border bg-canvas px-2 py-1.5 text-sm text-ink disabled:opacity-50';
const LABEL = 'mb-1 block text-xs text-ink-3';

export function PageProbePanel({ projectId, loginState }: { projectId: number | null; loginState: LoginStateView | null }) {
  const { t } = useTranslation();
  const [jobs, setJobs] = useState<JobCard[]>([]);
  const [jobsError, setJobsError] = useState<string | null>(null);
  const [jobId, setJobId] = useState('');
  const [flow, setFlow] = useState<ProbeFlow>('greet');
  const [openDetail, setOpenDetail] = useState(true);
  const [cityCode, setCityCode] = useState('');
  const [running, setRunning] = useState(false);
  const [report, setReport] = useState<PageProbeReport | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const jobsGenerationRef = useRef(0);

  const loadJobs = useCallback(
    async () => {
      const generation = ++jobsGenerationRef.current;
      setJobs([]);
      setJobsError(null);
      if (projectId === null) return;
      try {
        const list = await api.jobs.list({ sort: 'latest', limit: 100 }, projectId);
        if (generation !== jobsGenerationRef.current) return;
        setJobs(list.items);
      } catch (e) {
        if (generation !== jobsGenerationRef.current) return;
        setJobsError(t('probe.loadJobsFailed', { message: errorMessage(e) }));
      }
    },
    [projectId, t],
  );

  useEffect(() => {
    void loadJobs();
    return () => {
      jobsGenerationRef.current += 1;
    };
  }, [loadJobs]);

  // 换方向后上一方向的报告已不属于当前登录态：清掉，避免误回传
  useEffect(() => {
    setReport(null);
    setError(null);
  }, [projectId]);

  const body = probeBody(jobId, flow, openDetail, cityCode);
  const selected = jobs.find((job) => String(job.id) === jobId.trim()) ?? null;
  const browserRunning = loginState?.browser?.running === true;
  const disabled = projectId === null || running;

  const run = async () => {
    if (disabled) return;
    if (body === null) {
      setError(t('probe.invalidJob'));
      return;
    }
    setRunning(true);
    setError(null);
    setCopied(false);
    try {
      setReport(await api.dev.pageProbe(body, projectId ?? undefined));
    } catch (e) {
      setError(errorMessage(e));
      setReport(null);
    } finally {
      setRunning(false);
    }
  };

  const copy = async () => {
    if (!report) return;
    try {
      await navigator.clipboard.writeText(prettyJson(report));
      setCopied(true);
    } catch (e) {
      setCopied(false);
      setError(t('probe.copyFailed', { message: errorMessage(e) }));
    }
  };

  const driver = report?.chromedriver;
  const driverText = !driver
    ? ''
    : driver.running
      ? `${t('settings.chromedriverRunning', { port: driver.port ?? '-', version: driver.version ?? '-' })}${driver.owned ? '' : t('settings.chromedriverExternal')}`
      : `${t('settings.chromedriverStopped')}${driver.error ? ` · ${driver.error}` : ''}`;

  return (
    <>
      <p className="text-xs text-ink-3">{t('probe.hint')}</p>
      <p className="mt-1 text-xs text-ink-3">{t('probe.devOnly')}</p>
      {projectId === null ? <p className="mt-2 text-sm text-warn">{t('probe.noProject')}</p> : null}
      {projectId !== null && !browserRunning ? <p className="mt-2 text-sm text-warn">{t('probe.needsLogin')}</p> : null}
      {jobsError ? <p className="mt-2 text-sm text-bad">{jobsError}</p> : null}

      <div className="mt-3 flex flex-wrap items-end gap-3">
        <label className="block max-w-full text-sm">
          <span className={LABEL}>{t('probe.job')}</span>
          <select value={selected ? String(selected.id) : ''} onChange={(event) => setJobId(event.target.value)} disabled={disabled} className={INPUT}>
            <option value="">{t('probe.pickJob')}</option>
            {jobs.map((job) => (
              <option key={job.id} value={job.id}>
                #{job.id} · {job.company} · {job.title} · {job.city}
              </option>
            ))}
          </select>
        </label>
        <label className="block text-sm">
          <span className={LABEL}>{t('probe.jobId')}</span>
          <input type="number" min={1} step={1} value={jobId} onChange={(event) => setJobId(event.target.value)} placeholder={t('probe.jobIdPlaceholder')} className={`${INPUT} w-28`} />
        </label>
        <label className="block text-sm">
          <span className={LABEL}>{t('probe.flowLabel')}</span>
          <select value={flow} onChange={(event) => setFlow(event.target.value as ProbeFlow)} className={INPUT}>
            {PROBE_FLOWS.map((value) => (
              <option key={value} value={value}>
                {t(`probe.flows.${value}`)}
              </option>
            ))}
          </select>
        </label>
        {flow === 'greet' ? (
          <label className="flex items-center gap-2 pb-2 text-sm text-ink-2">
            <input type="checkbox" checked={openDetail} onChange={(event) => setOpenDetail(event.target.checked)} />
            {t('probe.openDetail')}
          </label>
        ) : null}
        <label className="block text-sm">
          <span className={LABEL}>{t('probe.cityCode')}</span>
          <input type="number" min={1} step={1} value={cityCode} onChange={(event) => setCityCode(event.target.value)} placeholder={t('probe.cityCodePlaceholder')} className={`${INPUT} w-36`} />
        </label>
        <button type="button" disabled={disabled} onClick={() => void run()} className={`${BUTTON} border-accent/40 text-accent hover:bg-accent-soft`}>
          {running ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <Play className="h-3.5 w-3.5" />}
          {running ? t('probe.running') : t('probe.run')}
        </button>
      </div>
      <p className="mt-2 text-xs text-ink-3">{t(`probe.flowHint.${flow}`)}</p>
      {flow === 'greet' && selected && !selected.encrypt_job_id ? <p className="mt-1 text-xs text-warn">{t('probe.noEncryptId')}</p> : null}
      {error ? <p className="mt-2 text-sm text-bad">{error}</p> : null}

      {report ? (
        <div className="mt-4">
          <div className="flex flex-wrap items-center gap-2 text-sm">
            <span className={`rounded-full px-2 py-0.5 text-xs font-medium ${TONE_BADGE[report.ok ? 'ok' : 'bad']}`}>
              {report.ok ? t('probe.summary.ok') : t('probe.summary.failed', { n: failedStepCount(report) })}
            </span>
            <span className="text-xs text-ink-3">{t('probe.clicks', { n: report.clicks })} · {formatTime(report.started_at)}</span>
            <span className={`text-xs ${report.chromedriver.running ? 'text-ink-3' : 'text-warn'}`}>{driverText}</span>
            <button type="button" onClick={() => void copy()} className={`${BUTTON} ml-auto`}>
              {copied ? <Check className="h-3.5 w-3.5" /> : <Copy className="h-3.5 w-3.5" />}
              {copied ? t('probe.copied') : t('probe.copy')}
            </button>
          </div>
          <ul className="mt-2 divide-y divide-border rounded-md border border-border font-mono text-xs">
            {report.steps.map((step) => {
              const skipped = skippedReason(step);
              return (
                <li key={step.step} className="flex items-baseline gap-2 px-3 py-1.5">
                  <span className={`shrink-0 ${!step.ok ? 'text-bad' : skipped ? 'text-ink-3' : 'text-ok'}`}>{step.step}</span>
                  <span className="min-w-0 flex-1 break-all text-ink-2">{probeStepStatus(step)}</span>
                </li>
              );
            })}
          </ul>
          <p className="mt-3 text-xs text-ink-3">{t('probe.result')}</p>
          <pre className="mt-1 max-h-96 overflow-auto rounded-md border border-border bg-canvas p-2 font-mono text-xs text-ink-2">{prettyJson(report)}</pre>
        </div>
      ) : null}
    </>
  );
}
