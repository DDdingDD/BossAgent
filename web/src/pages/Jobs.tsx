// 岗位库页面（PRD F-06-01）：筛选栏 + 列表（游标翻页）+ 详情抽屉（JobDrawer）。
// 数据：GET /api/jobs（筛选 / 排序 / cursor）；`/ws/agent` 的 jobs.updated 在采集每批入库后到达——
// 节流刷新首页并校准已加载列表（mergeFresh），顶栏显示最近入库统计（ARCH §5「UI 以 jobs.updated 提示评分已更新」）。
// 「登录」「启动采集」「继续处理未入库岗位」入口在 S8.3 接入；「分析新增」预填消息属于 M2。

import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { LoaderCircle, RefreshCw, RotateCcw, Search } from 'lucide-react';
import { api, errorMessage } from '../api';
import { JobDrawer } from '../components/JobDrawer';
import { PageHeader } from '../components/PageHeader';
import type { useAgentStream } from '../hooks/useAgentStream';
import { brandText, formatScore, locationText, scoreTone } from '../jobs/display';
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
import type { JobCard, JobsFilterMeta } from '../types';
import { formatTime } from '../util';

interface JobsProps {
  projectId: number | null;
  stream: ReturnType<typeof useAgentStream>;
}

/** 筛选变化后防抖，避免关键词每敲一键发一次请求。 */
const FILTER_DEBOUNCE_MS = 300;
/** 采集时每批入库都发 jobs.updated：首页刷新按此节流（尾沿触发，最后一批不会丢）。 */
const REFRESH_THROTTLE_MS = 3000;

const INPUT = 'rounded-md border border-border bg-canvas px-2 py-1.5 text-sm text-ink';
const SELECT = 'rounded-md border border-border bg-canvas px-2 py-1.5 text-ink';
const CHIP = 'rounded-full border border-border bg-canvas px-1.5 py-0 text-xs text-ink-3';
const BUTTON = 'inline-flex items-center gap-1 rounded-md border border-border bg-raised px-2 py-1 text-xs text-ink-2 hover:bg-hover hover:text-ink disabled:cursor-default disabled:opacity-50';

export function Jobs({ projectId, stream }: JobsProps) {
  const { t } = useTranslation();
  const [filter, setFilter] = useState<JobsFilter>(DEFAULT_FILTER);
  const [applied, setApplied] = useState<JobsFilter>(DEFAULT_FILTER);
  const [meta, setMeta] = useState<JobsFilterMeta | null>(null);
  const [items, setItems] = useState<JobCard[]>([]);
  const [total, setTotal] = useState(0);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [selectedId, setSelectedId] = useState<number | null>(null);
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

  // 筛选项元数据只取城市列表（其余下拉用固定 BOSS 标签）；拉取失败时城市退化为文本框
  useEffect(() => {
    let cancelled = false;
    api.jobs
      .filtersMeta()
      .then((value) => {
        if (!cancelled) setMeta(value);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    const timer = window.setTimeout(() => setApplied(filter), FILTER_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [filter]);

  // 切方向：关闭上一方向的详情抽屉
  useEffect(() => {
    setSelectedId(null);
  }, [projectId]);

  // 首页列表：方向 / 生效筛选变化时重拉；校验失败时保留旧列表，由筛选栏提示
  useEffect(() => {
    if (projectId === null) {
      setItems([]);
      setTotal(0);
      setNextCursor(null);
      return undefined;
    }
    const { query, error: queryError } = buildQuery(applied);
    if (queryError) return undefined;
    let cancelled = false;
    const generation = ++listGenerationRef.current;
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
        if (cancelled) return;
        setError(errorMessage(e));
        setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [projectId, applied]);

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

  if (projectId === null) {
    return (
      <div className="flex h-full flex-col">
        <PageHeader title={t('jobs.title')} />
        <div className="p-6 text-sm text-ink-3">{t('jobs.noProject')}</div>
      </div>
    );
  }

  return (
    <div className="flex h-full flex-col">
      <PageHeader title={t('jobs.title')}>
        {jobsUpdated ? (
          <span className="rounded-full bg-ok-soft px-2 py-0.5 text-xs text-ok">
            {jobsUpdated.reason === 'collection'
              ? t('jobs.ingested', { inserted: jobsUpdated.inserted, updated: jobsUpdated.updated })
              : t('jobs.updatedGeneric')}
          </span>
        ) : null}
        <span className="text-xs text-ink-3">{loading ? t('common.loading') : t('jobs.total', { total })}</span>
        <button type="button" onClick={refetch} disabled={loading} className={BUTTON} title={t('jobs.filter.refresh')}>
          <RefreshCw className={`h-3.5 w-3.5 ${loading ? 'animate-spin' : ''}`} />
        </button>
      </PageHeader>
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
            onSelect={setSelectedId}
            onRefresh={refetch}
            onLoadMore={() => void loadMore()}
          />
        </div>
        {selectedId !== null ? <JobDrawer jobId={selectedId} projectId={projectId} onClose={() => setSelectedId(null)} onViewed={markViewed} /> : null}
      </div>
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
  onSelect: (id: number) => void;
  onRefresh: () => void;
  onLoadMore: () => void;
}

function JobList({ items, total, loading, loadingMore, hasMore, selectedId, onSelect, onRefresh, onLoadMore }: JobListProps) {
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
