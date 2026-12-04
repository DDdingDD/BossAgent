// 采集配置表单（PRD F-02-02）：关键词 / 城市 / 筛选条件 / 数量上限 / 最低薪资 / 黑名单 → PUT /api/projects/:id/config。
// 城市码与筛选项选项来自 GET /api/jobs/filters/meta（与后端共用同一张码表）；校验以服务端为准：
// 400 VALIDATION 的 details.errors 按字段路径显示在对应控件下。保存后由后端同步 AGENTS.md，不会启动采集。

import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { LoaderCircle, RefreshCw } from 'lucide-react';
import { ApiError, api, errorMessage } from '../api';
import {
  errorsFromDetails,
  errorsUnder,
  FILTER_KEYS,
  formFromConfig,
  LIMIT_FIELDS,
  lineIndexOf,
  MAX_CITIES,
  MAX_KEYWORDS,
  patchFromForm,
  rootErrors,
  type ConfigFormState,
  type LimitField,
} from '../collection/configForm';
import type { FieldError, FilterOption, JobsFilterMeta, Project } from '../types';
import { isRecord } from '../util';
import { Modal } from './Modal';

interface CollectionConfigFormProps {
  project: Project;
  /** 城市码表与筛选项；未加载时城市不可选、筛选只剩「不限」。 */
  meta: JobsFilterMeta | null;
  onRetryMeta: () => void;
  onClose: () => void;
  /** 保存成功（父组件刷新方向并提示）。 */
  onSaved: (project: Project) => void;
}

const INPUT = 'rounded-md border border-border bg-canvas px-2 py-1.5 text-sm text-ink disabled:opacity-50';
const LABEL = 'block text-sm font-medium text-ink-2';
const HINT = 'mt-1 block text-xs text-ink-3';
const BUTTON = 'inline-flex items-center gap-1 rounded-md border border-border bg-raised px-3 py-1.5 text-sm text-ink-2 hover:bg-hover hover:text-ink disabled:cursor-default disabled:opacity-50';
const PRIMARY = 'inline-flex items-center gap-1 rounded-md bg-accent px-3 py-1.5 text-sm font-medium text-white hover:bg-accent-hover disabled:cursor-default disabled:opacity-50';

/** 筛选项按 `group` 分段（相同 group 的连续选项合并为一个 optgroup）。 */
function groupOptions(options: FilterOption[]): { label: string; items: FilterOption[] }[] {
  const groups: { label: string; items: FilterOption[] }[] = [];
  for (const option of options) {
    const last = groups[groups.length - 1];
    if (option.group && last?.label === option.group) last.items.push(option);
    else groups.push({ label: option.group ?? '', items: [option] });
  }
  return groups;
}

function Errors({ messages }: { messages: string[] }) {
  if (messages.length === 0) return null;
  return (
    <ul className="mt-1 space-y-0.5 text-xs text-bad">
      {messages.map((message, i) => (
        <li key={i}>{message}</li>
      ))}
    </ul>
  );
}

export function CollectionConfigForm({ project, meta, onRetryMeta, onClose, onSaved }: CollectionConfigFormProps) {
  const { t } = useTranslation();
  const [form, setForm] = useState<ConfigFormState>(() => formFromConfig(project.config));
  const [errors, setErrors] = useState<FieldError[]>([]);
  const [topError, setTopError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  // 换方向 / 保存后重新加载（updated_at 变化）→ 用已保存配置重新填充
  useEffect(() => {
    setForm(formFromConfig(project.config));
    setErrors([]);
    setTopError(null);
  }, [project.id, project.updated_at]);

  // 城市码：码表优先，已保存的城市兜底（码表拉取失败时仍能原样保存）
  const cityCodes = new Map<string, number>();
  for (const city of meta?.cities ?? []) cityCodes.set(city.name, city.code);
  const savedCities = project.config.cities;
  if (isRecord(savedCities)) {
    for (const [name, code] of Object.entries(savedCities)) {
      if (typeof code === 'number') cityCodes.set(name, code);
    }
  }
  const cityNames = [...new Set([...(meta?.cities ?? []).map((city) => city.name), ...form.cities])];
  const cityCountError = form.cities.length > MAX_CITIES ? t('collectConfig.tooManyCities', { max: MAX_CITIES }) : null;

  const update = (patch: Partial<ConfigFormState>) => setForm((previous) => ({ ...previous, ...patch }));

  const toggleCity = (name: string) =>
    update({ cities: form.cities.includes(name) ? form.cities.filter((city) => city !== name) : [...form.cities, name] });

  const save = async () => {
    if (saving) return;
    setSaving(true);
    setErrors([]);
    setTopError(null);
    const { patch, unknownCities } = patchFromForm(form, cityCodes);
    if (unknownCities.length > 0) {
      setTopError(t('collectConfig.unknownCities', { cities: unknownCities.join('、') }));
      setSaving(false);
      return;
    }
    try {
      onSaved(await api.projects.updateConfig(project.id, patch));
    } catch (e) {
      if (e instanceof ApiError && e.code === 'VALIDATION') {
        const list = errorsFromDetails(e.details);
        setErrors(list);
        // 字段错误就地显示；顶层（如 config）或形状异常时显示服务端摘要
        setTopError(list.length > 0 && rootErrors(list).length === 0 ? null : e.message);
      } else {
        setTopError(errorMessage(e));
      }
    } finally {
      setSaving(false);
    }
  };

  const keywordMessages = errorsUnder(errors, 'keywords').map((e) => {
    const line = lineIndexOf(e.field, 'keywords');
    return line === null ? e.message : `${t('collectConfig.line', { n: line })}：${e.message}`;
  });
  const filterOptions = (key: (typeof FILTER_KEYS)[number]) => meta?.fields[key]?.options ?? [];

  return (
    <Modal
      title={t('collectConfig.title')}
      onClose={onClose}
      wide
      footer={
        <div className="flex items-center gap-3">
          <span className="min-w-0 flex-1 text-xs text-ink-3">{t('collectConfig.footerHint')}</span>
          <button type="button" onClick={onClose} className={BUTTON}>
            {t('common.cancel')}
          </button>
          <button type="button" disabled={saving} onClick={() => void save()} className={PRIMARY}>
            {saving ? <LoaderCircle className="h-4 w-4 animate-spin" /> : null}
            {saving ? t('collectConfig.saving') : t('collectConfig.save')}
          </button>
        </div>
      }
    >
      <div className="grid gap-4 sm:grid-cols-2">
        <label className="sm:col-span-2">
          <span className={LABEL}>{t('collectConfig.keywords')}</span>
          <textarea
            value={form.keywords}
            onChange={(e) => update({ keywords: e.target.value })}
            rows={3}
            placeholder={t('collectConfig.keywordsPlaceholder')}
            className={`${INPUT} mt-1 w-full resize-y leading-6`}
            aria-label={t('collectConfig.keywords')}
          />
          <span className={HINT}>{t('collectConfig.keywordsHint', { max: MAX_KEYWORDS })}</span>
          <Errors messages={keywordMessages} />
        </label>

        <div className="sm:col-span-2">
          <span className={LABEL}>{t('collectConfig.cities')}</span>
          <div className="mt-1 max-h-36 overflow-y-auto rounded-md border border-border bg-canvas p-2">
            {meta === null ? (
              <div className="flex items-center gap-2 text-xs text-ink-3">
                {t('collectConfig.citiesUnavailable')}
                <button type="button" onClick={onRetryMeta} className="inline-flex items-center gap-1 rounded border border-border px-1.5 py-0.5 text-xs text-ink-2 hover:bg-hover">
                  <RefreshCw className="h-3 w-3" />
                  {t('common.retry')}
                </button>
              </div>
            ) : null}
            {cityNames.length > 0 ? (
              <div className="flex flex-wrap gap-1.5">
                {cityNames.map((name) => {
                  const on = form.cities.includes(name);
                  return (
                    <button
                      key={name}
                      type="button"
                      aria-pressed={on}
                      disabled={!on && form.cities.length >= MAX_CITIES}
                      onClick={() => toggleCity(name)}
                      className={`rounded-full border px-2 py-0.5 text-xs disabled:cursor-default disabled:opacity-40 ${on ? 'border-accent/40 bg-accent-soft text-accent' : 'border-border bg-panel text-ink-2 hover:bg-hover'}`}
                    >
                      {name}
                    </button>
                  );
                })}
              </div>
            ) : null}
          </div>
          <div className="mt-1 flex flex-wrap gap-x-3 text-xs text-ink-3">
            <span className={cityCountError ? 'text-bad' : undefined}>{cityCountError ?? t('collectConfig.selected', { n: form.cities.length, max: MAX_CITIES })}</span>
            <span>{t('collectConfig.citiesHint')}</span>
          </div>
          <Errors messages={errorsUnder(errors, 'cities').map((e) => e.message)} />
        </div>

        <div className="text-sm font-medium text-ink-2 sm:col-span-2">{t('collectConfig.filters')}</div>
        {FILTER_KEYS.map((key) => {
          const options = filterOptions(key);
          const value = form.filters[key];
          // 已保存的代码不在当前选项里（码表回退 / 变化）：仍作为选项显示，避免静默改成「不限」
          const orphan = value && !options.some((option) => option.value === value);
          return (
            <label key={key} className="block">
              <span className={LABEL}>{t(`collectConfig.filter.${key}`, { defaultValue: meta?.fields[key]?.label ?? key })}</span>
              <select
                value={value}
                disabled={meta === null}
                onChange={(e) => update({ filters: { ...form.filters, [key]: e.target.value } })}
                className={`${INPUT} mt-1 w-full`}
                aria-label={t(`collectConfig.filter.${key}`)}
              >
                <option value="">{t('collectConfig.any')}</option>
                {orphan ? <option value={value}>{value}</option> : null}
                {groupOptions(options).map((group, i) =>
                  group.label ? (
                    <optgroup key={i} label={group.label}>
                      {group.items.map((option) => (
                        <option key={option.value} value={option.value}>
                          {option.label}
                        </option>
                      ))}
                    </optgroup>
                  ) : (
                    group.items.map((option) => (
                      <option key={option.value} value={option.value}>
                        {option.label}
                      </option>
                    ))
                  ),
                )}
              </select>
              <Errors messages={errorsUnder(errors, `filters.${key}`).map((e) => e.message)} />
            </label>
          );
        })}

        <div className="text-sm font-medium text-ink-2 sm:col-span-2">{t('collectConfig.limits')}</div>
        {(Object.keys(LIMIT_FIELDS) as LimitField[]).map((field) => {
          const { key, min, max } = LIMIT_FIELDS[field];
          return (
            <label key={field} className="block">
              <span className={LABEL}>{t(`collectConfig.${field}`)}</span>
              <input
                type="number"
                min={min}
                max={max}
                step={1}
                value={form[field]}
                onChange={(e) => update({ [field]: e.target.value } as Partial<ConfigFormState>)}
                className={`${INPUT} mt-1 w-full`}
                aria-label={t(`collectConfig.${field}`)}
              />
              <span className={HINT}>{t('collectConfig.range', { min, max })}</span>
              <Errors messages={errorsUnder(errors, `limits.${key}`).map((e) => e.message)} />
            </label>
          );
        })}

        <label className="block">
          <span className={LABEL}>{t('collectConfig.minSalary')}</span>
          <input
            type="text"
            inputMode="decimal"
            value={form.minSalary}
            onChange={(e) => update({ minSalary: e.target.value })}
            placeholder={t('collectConfig.any')}
            className={`${INPUT} mt-1 w-full`}
            aria-label={t('collectConfig.minSalary')}
          />
          <span className={HINT}>{t('collectConfig.minSalaryHint')}</span>
          <Errors messages={errorsUnder(errors, 'min_salary').map((e) => e.message)} />
        </label>

        <label className="block">
          <span className={LABEL}>{t('collectConfig.blacklistKeywords')}</span>
          <textarea
            value={form.blacklistKeywords}
            onChange={(e) => update({ blacklistKeywords: e.target.value })}
            rows={2}
            className={`${INPUT} mt-1 w-full resize-y leading-6`}
            aria-label={t('collectConfig.blacklistKeywords')}
          />
          <Errors messages={errorsUnder(errors, 'blacklist.keywords').map((e) => e.message)} />
        </label>
        <label className="block">
          <span className={LABEL}>{t('collectConfig.blacklistCompanies')}</span>
          <textarea
            value={form.blacklistCompanies}
            onChange={(e) => update({ blacklistCompanies: e.target.value })}
            rows={2}
            className={`${INPUT} mt-1 w-full resize-y leading-6`}
            aria-label={t('collectConfig.blacklistCompanies')}
          />
          <span className={HINT}>{t('collectConfig.blacklistHint')}</span>
          <Errors messages={errorsUnder(errors, 'blacklist.companies').map((e) => e.message)} />
        </label>
        <Errors messages={errors.filter((e) => e.field === 'blacklist').map((e) => e.message)} />
      </div>
      {topError ? <div className="mt-4 rounded-md border border-bad/40 bg-bad-soft px-3 py-2 text-sm text-bad">{topError}</div> : null}
    </Modal>
  );
}
