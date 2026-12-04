// 岗位库页面的纯逻辑：筛选表单 → `GET /api/jobs` 查询参数、游标分页合并、`jobs.updated` 后的首页合并。
// 不依赖 DOM / React，Vitest 在 node 环境下直接测试。服务端校验见 `backend/src/jobs/query.rs` JobFilter::from_query。

import type { JobCard } from '../types';

export type JobSort = 'latest' | 'score' | 'salary';
export type LiveStatus = '' | 'open' | 'closed' | 'unknown';

/** 筛选表单：文本字段保留用户原样输入，数值校验在 buildQuery 里做（PRD F-06-01）。 */
export interface JobsFilter {
  keyword: string;
  city: string;
  /** 月薪下限 / 上限（K） */
  salaryMin: string;
  salaryMax: string;
  /** BOSS 经验标签，精确匹配（「3-5年」） */
  experience: string;
  /** 学历下限：大专 / 本科 / 硕士 / 博士 */
  degree: string;
  scoreMin: string;
  onlyNew: boolean;
  candidatesOnly: boolean;
  liveStatus: LiveStatus;
  sort: JobSort;
}

export const DEFAULT_FILTER: JobsFilter = {
  keyword: '',
  city: '',
  salaryMin: '',
  salaryMax: '',
  experience: '',
  degree: '',
  scoreMin: '',
  onlyNew: false,
  candidatesOnly: false,
  liveStatus: '',
  sort: 'latest',
};

/** 固定选项与 BOSS 筛选项标签一致（zhipin/filters.rs 内置表）；城市列表来自 filters/meta。 */
export const EXPERIENCE_OPTIONS = ['在校生', '应届生', '经验不限', '1年以内', '1-3年', '3-5年', '5-10年', '10年以上'] as const;
export const DEGREE_OPTIONS = ['大专', '本科', '硕士', '博士'] as const;
export const SCORE_MIN_OPTIONS = ['3', '3.5', '4', '4.5'] as const;
export const SORT_OPTIONS: JobSort[] = ['latest', 'score', 'salary'];
export const LIVE_STATUS_OPTIONS: Exclude<LiveStatus, ''>[] = ['open', 'closed', 'unknown'];

/** 每页条数（服务端上限 200）。 */
export const PAGE_SIZE = 50;
/** 服务端校验范围：薪资 0–10000 K，分数 0–5。 */
export const SALARY_MAX_K = 10000;
export const SCORE_MAX = 5;

/** 校验失败的字段；页面据提示并不发请求。 */
export type JobsQueryError = 'salaryMin' | 'salaryMax' | 'salaryRange' | 'scoreMin';

export interface JobsQuery {
  query: Record<string, string | number>;
  error: JobsQueryError | null;
}

/** 数字输入：空 → undefined；非有限数 → null。 */
export function parseNumberInput(text: string): number | null | undefined {
  const trimmed = text.trim();
  if (!trimmed) return undefined;
  const value = Number(trimmed);
  return Number.isFinite(value) ? value : null;
}

/** 表单 → 查询参数：空值不发，布尔 → `1`，`sort` 总是携带；`cursor` 由调用方翻页时附加。 */
export function buildQuery(filter: JobsFilter): JobsQuery {
  const query: Record<string, string | number> = { sort: filter.sort };
  const text = (key: string, value: string) => {
    const trimmed = value.trim();
    if (trimmed) query[key] = trimmed;
  };
  text('keyword', filter.keyword);
  text('city', filter.city);
  text('experience', filter.experience);
  text('degree', filter.degree);
  if (filter.liveStatus) query.live_status = filter.liveStatus;
  if (filter.onlyNew) query.is_new = 1;
  if (filter.candidatesOnly) query.candidates_only = 1;

  const min = parseNumberInput(filter.salaryMin);
  const max = parseNumberInput(filter.salaryMax);
  if (min === null || (min !== undefined && (min < 0 || min > SALARY_MAX_K))) return { query, error: 'salaryMin' };
  if (max === null || (max !== undefined && (max < 0 || max > SALARY_MAX_K))) return { query, error: 'salaryMax' };
  if (min !== undefined && max !== undefined && min > max) return { query, error: 'salaryRange' };
  if (min !== undefined) query.salary_min = min;
  if (max !== undefined) query.salary_max = max;

  const score = parseNumberInput(filter.scoreMin);
  if (score === null || (score !== undefined && (score < 0 || score > SCORE_MAX))) return { query, error: 'scoreMin' };
  if (score !== undefined) query.score_min = score;
  return { query, error: null };
}

/** 是否与默认筛选相同（「重置」按钮据此回到初始列表）。 */
export function isDefaultFilter(filter: JobsFilter): boolean {
  return (
    !filter.keyword.trim() &&
    !filter.city &&
    !filter.salaryMin.trim() &&
    !filter.salaryMax.trim() &&
    !filter.experience &&
    !filter.degree &&
    !filter.scoreMin &&
    !filter.onlyNew &&
    !filter.candidatesOnly &&
    !filter.liveStatus &&
    filter.sort === DEFAULT_FILTER.sort
  );
}

/** 游标翻页：按 id 去重后追加（入库后重排可能让同一岗位跨页重复出现）。 */
export function mergePage(existing: JobCard[], incoming: JobCard[]): JobCard[] {
  const seen = new Set(existing.map((item) => item.id));
  return [...existing, ...incoming.filter((item) => !seen.has(item.id))];
}

/**
 * `jobs.updated` 后用新首页校准已加载列表：已存在的岗位就地刷新（评分 / 在招状态可能变了），
 * 新岗位插到最前，后续页保留。只是近似排序——翻页仍以服务端游标为准。
 */
export function mergeFresh(existing: JobCard[], fresh: JobCard[]): JobCard[] {
  const freshById = new Map(fresh.map((item) => [item.id, item]));
  const kept = existing.map((item) => {
    const replacement = freshById.get(item.id);
    if (replacement) freshById.delete(item.id);
    return replacement ?? item;
  });
  const added = fresh.filter((item) => freshById.has(item.id));
  return [...added, ...kept];
}
