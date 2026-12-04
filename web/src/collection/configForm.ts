// 采集配置表单 ⇄ `projects.config_json`（PRD F-02-02、ARCH §10.2）的纯映射，便于 Vitest 直接测试。
// 校验以服务端为准：这里只做格式整理（拆行 / 去重 / 全角归一）与字段错误的归类，不在前端重复范围校验。

import { isTerminal } from '../hooks/useTaskStream';
import type { CollectionConfig, FieldError, TaskView } from '../types';
import { isRecord } from '../util';

/** 筛选字段键（即搜索页 URL 参数名），顺序同 ARCH §10.2。 */
export const FILTER_KEYS = ['position', 'jobType', 'salary', 'experience', 'degree', 'industry', 'scale', 'stage'] as const;
export type FilterKey = (typeof FILTER_KEYS)[number];

export const MAX_KEYWORDS = 10;
export const MAX_CITIES = 10;

/** 数量上限：表单字段 → 配置键、合法区间与缺省值（同 Rust `Limits`）。 */
export const LIMIT_FIELDS = {
  newJobTarget: { key: 'new_job_target', min: 1, max: 200, fallback: 40 },
  maxJobs: { key: 'max_jobs', min: 1, max: 500, fallback: 100 },
  maxScrolls: { key: 'max_scrolls', min: 1, max: 100, fallback: 30 },
} as const;
export type LimitField = keyof typeof LIMIT_FIELDS;

export interface ConfigFormState {
  /** 每行一个关键词。 */
  keywords: string;
  /** 已选城市名（城市码由筛选项元数据提供）。 */
  cities: string[];
  filters: Record<FilterKey, string>;
  newJobTarget: string;
  maxJobs: string;
  maxScrolls: string;
  /** K / 月；空串 = 不限。 */
  minSalary: string;
  /** 每行一个。 */
  blacklistKeywords: string;
  blacklistCompanies: string;
}

function emptyFilters(): Record<FilterKey, string> {
  return { position: '', jobType: '', salary: '', experience: '', degree: '', industry: '', scale: '', stage: '' };
}

export function emptyForm(): ConfigFormState {
  return {
    keywords: '',
    cities: [],
    filters: emptyFilters(),
    newJobTarget: String(LIMIT_FIELDS.newJobTarget.fallback),
    maxJobs: String(LIMIT_FIELDS.maxJobs.fallback),
    maxScrolls: String(LIMIT_FIELDS.maxScrolls.fallback),
    minSalary: '',
    blacklistKeywords: '',
    blacklistCompanies: '',
  };
}

function asString(value: unknown): string {
  if (typeof value === 'string') return value;
  return typeof value === 'number' && Number.isFinite(value) ? String(value) : '';
}

function asNumber(value: unknown): number | null {
  if (typeof value === 'number' && Number.isFinite(value)) return value;
  if (typeof value === 'string' && value.trim() && Number.isFinite(Number(value))) return Number(value);
  return null;
}

export function splitLines(text: string): string[] {
  return text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
}

/** 与 Rust `normalize_keyword` 一致：全角空格 / 括号转半角，连续空白压成一个空格。 */
export function normalizeKeyword(raw: string): string {
  return raw
    .replace(/　/g, ' ')
    .replace(/（/g, '(')
    .replace(/）/g, ')')
    .split(/\s+/)
    .filter(Boolean)
    .join(' ');
}

/** 文本区 → 规范化去重后的列表（关键词与黑名单共用）。 */
export function parseKeywordList(text: string): string[] {
  const out: string[] = [];
  for (const raw of splitLines(text)) {
    const keyword = normalizeKeyword(raw);
    if (keyword && !out.includes(keyword)) out.push(keyword);
  }
  return out;
}

/** 已保存配置 → 表单；新建方向（`{}`）与缺省键得到默认值。 */
export function formFromConfig(config: CollectionConfig | Record<string, unknown> | null | undefined): ConfigFormState {
  const form = emptyForm();
  if (!config || !isRecord(config)) return form;
  form.keywords = Array.isArray(config.keywords) ? config.keywords.map(asString).filter(Boolean).join('\n') : '';
  const cities = config.cities;
  form.cities = isRecord(cities) ? Object.keys(cities) : [];
  if (isRecord(config.filters)) {
    for (const key of FILTER_KEYS) form.filters[key] = asString(config.filters[key]);
  }
  if (isRecord(config.limits)) {
    for (const field of Object.keys(LIMIT_FIELDS) as LimitField[]) {
      const value = asNumber(config.limits[LIMIT_FIELDS[field].key]);
      if (value !== null) form[field] = String(value);
    }
  }
  const salary = asNumber(config.min_salary);
  form.minSalary = salary !== null && salary > 0 ? String(salary) : '';
  if (isRecord(config.blacklist)) {
    form.blacklistKeywords = Array.isArray(config.blacklist.keywords) ? config.blacklist.keywords.map(asString).filter(Boolean).join('\n') : '';
    form.blacklistCompanies = Array.isArray(config.blacklist.companies) ? config.blacklist.companies.map(asString).filter(Boolean).join('\n') : '';
  }
  return form;
}

export interface ConfigPatch {
  patch: Record<string, unknown>;
  /** 已选但城市表里没有的城市：给不出城市码，不能提交。 */
  unknownCities: string[];
}

/** 空串原样返回；能解析为数字的转为 number，否则原样发送，由服务端报字段错误。 */
function numberOrRaw(text: string): number | string {
  const n = Number(text);
  return text !== '' && Number.isFinite(n) ? n : text;
}

/** 表单 → `PUT /api/projects/:id/config` 请求体（6 个已知键全量发送；服务端按键合并）。 */
export function patchFromForm(form: ConfigFormState, cityCodes: ReadonlyMap<string, number>): ConfigPatch {
  const cities: Record<string, number> = {};
  const unknownCities: string[] = [];
  for (const name of form.cities) {
    const code = cityCodes.get(name);
    if (code === undefined) unknownCities.push(name);
    else cities[name] = code;
  }
  const limits: Record<string, unknown> = {};
  for (const field of Object.keys(LIMIT_FIELDS) as LimitField[]) {
    const text = form[field].trim();
    if (text) limits[LIMIT_FIELDS[field].key] = numberOrRaw(text);
  }
  const filters: Record<string, string> = {};
  for (const key of FILTER_KEYS) filters[key] = form.filters[key].trim();
  return {
    patch: {
      keywords: parseKeywordList(form.keywords),
      cities,
      filters,
      limits,
      min_salary: form.minSalary.trim() ? numberOrRaw(form.minSalary.trim()) : null,
      blacklist: { keywords: parseKeywordList(form.blacklistKeywords), companies: parseKeywordList(form.blacklistCompanies) },
    },
    unknownCities,
  };
}

/** 400 `VALIDATION` 的 `details`（`{errors: [...]}` 或数组）→ 字段错误；形状不对视为空。 */
export function errorsFromDetails(details: unknown): FieldError[] {
  const raw = Array.isArray(details) ? details : isRecord(details) && Array.isArray(details.errors) ? details.errors : [];
  return raw.filter((e): e is FieldError => isRecord(e) && typeof e.field === 'string' && typeof e.message === 'string');
}

/** `field` 是否落在 `prefix` 之下：`keywords`、`keywords[2]`、`limits.max_jobs`。 */
function isUnder(field: string, prefix: string): boolean {
  return field === prefix || field.startsWith(`${prefix}.`) || field.startsWith(`${prefix}[`);
}

export function errorsUnder(errors: FieldError[], prefix: string): FieldError[] {
  return errors.filter((e) => isUnder(e.field, prefix));
}

const ROOT_KEYS = ['keywords', 'cities', 'filters', 'limits', 'min_salary', 'blacklist'];

/** 不属于任何已知顶层键的错误（如 `config`），显示在表单顶部。 */
export function rootErrors(errors: FieldError[]): FieldError[] {
  return errors.filter((e) => !ROOT_KEYS.some((key) => isUnder(e.field, key)));
}

/** `keywords[2]` 这类行下标 → 行号（从 1 起）；其他路径为 null。 */
export function lineIndexOf(field: string, prefix: string): number | null {
  const match = new RegExp(`^${prefix}\\[(\\d+)\\]$`).exec(field);
  return match ? Number(match[1]) + 1 : null;
}

/** 历史任务（id 倒序）里可续采的断点快照（PRD F-02-05）：最近一个带 `stats.partial_file` 的终态任务。
 *  更新的断点续采任务若已全部处理完（`done` 且不带 `partial_file`），服务端已删除快照 → 没有可续采的。 */
export function findPartialFile(tasks: TaskView[]): { file: string; pending: number } | null {
  for (const task of tasks) {
    if (!isTerminal(task.status)) continue;
    const file = task.stats?.partial_file;
    if (typeof file === 'string' && file) {
      const pending = task.stats?.pending_details;
      return { file, pending: typeof pending === 'number' ? pending : 0 };
    }
    if (task.params?.mode === 'process_partial' && task.status === 'done') return null;
  }
  return null;
}

/** 启动登录 / 采集 / 续采的失败码 → 文案键（`collection.error.*`）；其余直接显示服务端 message。 */
export function startErrorKey(code: string): string | null {
  const keys = ['TASK_RUNNING', 'BROWSER_BUSY', 'CDP_PORT_IN_USE', 'LOGIN_REQUIRED', 'VALIDATION', 'SIDECAR_UNAVAILABLE', 'NOT_FOUND'];
  return keys.includes(code) ? `collection.error.${code}` : null;
}
