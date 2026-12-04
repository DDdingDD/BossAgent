// 岗位详情抽屉（PRD F-06-02）：岗位页内右侧面板，读取 GET /api/jobs/:id（读取即清零 is_new）。
// M1 展示 JD / 公司 / HR / 粗评分与理由 / 福利 + 「在 BOSS 直聘查看」外链；
// Agent 评估、加入候选、简历、面试、沟通等入口在 M2+ 接入——不放空按钮。

import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { ExternalLink, X } from 'lucide-react';
import { api, errorMessage } from '../api';
import { brandText, formatCoverage, formatScore, gateKey, locationText, scoreTone } from '../jobs/display';
import type { CoarseReasons, JobDetail } from '../types';
import { formatTime } from '../util';

interface JobDrawerProps {
  jobId: number;
  projectId: number | null;
  onClose: () => void;
  /** 详情读取成功后通知列表清零 is_new（服务端已清零）。 */
  onViewed: (id: number) => void;
}

const GATE_TONE = {
  matched: 'bg-ok-soft text-ok',
  near: 'bg-warn-soft text-warn',
  risk: 'bg-bad-soft text-bad',
  unknown: 'bg-canvas text-ink-3 border border-border',
} as const;

const CHIP = 'rounded-full border border-border bg-canvas px-2 py-0.5 text-xs text-ink-2';

export function JobDrawer({ jobId, projectId, onClose, onViewed }: JobDrawerProps) {
  const { t } = useTranslation();
  const [job, setJob] = useState<JobDetail | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const callbacks = useRef({ onClose, onViewed });
  callbacks.current = { onClose, onViewed };

  useEffect(() => {
    let cancelled = false;
    setJob(null);
    setError(null);
    setLoading(true);
    api.jobs
      .get(jobId, projectId ?? undefined)
      .then((detail) => {
        if (cancelled) return;
        setJob(detail);
        setLoading(false);
        callbacks.current.onViewed(jobId);
      })
      .catch((e: unknown) => {
        if (cancelled) return;
        setError(errorMessage(e));
        setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [jobId, projectId]);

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
        {job ? <DrawerBody job={job} /> : null}
      </div>
    </aside>
  );
}

function DrawerBody({ job }: { job: JobDetail }) {
  const { t } = useTranslation();
  const reasons = job.coarse_reasons;
  const brand = brandText(job.brand);
  const external = job.url.startsWith('https://') ? job.url : null;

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
        <h3 className="text-sm font-semibold text-ink">{t('jobs.drawer.company')}</h3>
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
