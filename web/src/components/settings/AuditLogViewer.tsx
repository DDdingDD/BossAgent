// 审计日志查看器（M6，PRD F-09-06；ARCH §9.2）：按方向 / 动作分组 / 结果筛选，键集翻页「加载更早」，每行可展开 detail。
// 筛选由服务端执行（GET /api/audit?project_id=&action=&result=&cursor=）；detail 在写入前已脱敏，这里只做展示。
// 票据 id + 状态版本变化（新建 / 批准 / 拒绝 / 消费）时刷新第一页。

import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { ChevronDown, LoaderCircle, RefreshCw } from 'lucide-react';
import { api, errorMessage } from '../../api';
import { TONE_BADGE } from '../../messaging/write';
import type { AuditItem, Project } from '../../types';
import { formatTime, prettyJson } from '../../util';
import { AUDIT_GROUPS, RESULT_FILTERS, actionGroup, actionLabelKey, detailEntries, groupLabelKey, resultFilterParam, resultTone, targetText, type ResultFilter } from './auditView';
import { createLatestRequestGate } from './auditRefresh';

const PAGE_SIZE = 50;
const SELECT = 'rounded-md border border-border bg-panel px-2 py-1 text-xs text-ink-2 hover:bg-hover';
const BUTTON = 'inline-flex items-center gap-1 rounded-md border border-border px-2 py-1 text-xs text-ink-2 hover:bg-hover disabled:cursor-not-allowed disabled:opacity-50';
const TH = 'px-2 py-1.5 text-left text-xs font-medium text-ink-3';

interface AuditLogViewerProps {
  projects: Project[];
  /** 排序后的票据 id + 状态版本：变化时刷新第一页。 */
  confirmationVersion: string;
}

interface Page {
  items: AuditItem[];
  nextCursor: number | null;
}

export function AuditLogViewer({ projects, confirmationVersion }: AuditLogViewerProps) {
  const { t } = useTranslation();
  const [projectId, setProjectId] = useState<number | ''>('');
  const [group, setGroup] = useState('');
  const [result, setResult] = useState<ResultFilter>('all');
  const [page, setPage] = useState<Page | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const requestGate = useRef(createLatestRequestGate());

  const params = useCallback(
    () => ({ limit: PAGE_SIZE, project_id: projectId === '' ? undefined : projectId, action: group === '' ? undefined : `${group}.`, result: resultFilterParam(result) }),
    [projectId, group, result],
  );

  /** `cursor` 为空取第一页（替换），否则追加更早的记录；只有最新请求可以提交状态。 */
  const load = useCallback(
    async (cursor?: number) => {
      const generation = requestGate.current.next();
      setLoading(true);
      try {
        const response = await api.audit.list({ ...params(), cursor });
        if (!requestGate.current.isCurrent(generation)) return;
        const next = { items: response.items, nextCursor: response.next_cursor };
        setError(null);
        setPage((previous) => {
          if (!requestGate.current.isCurrent(generation)) return previous;
          return cursor !== undefined && previous ? { items: [...previous.items, ...next.items], nextCursor: next.nextCursor } : next;
        });
      } catch (e) {
        if (requestGate.current.isCurrent(generation)) setError(errorMessage(e));
      } finally {
        if (requestGate.current.isCurrent(generation)) setLoading(false);
      }
    },
    [params],
  );

  // 筛选变化 → 回到第一页；旧请求（包括卸载前发出的）全部失效
  useEffect(() => {
    setPage(null);
    void load();
    return () => requestGate.current.invalidate();
  }, [load]);

  // 票据状态变化 → 刷新第一页（保留当前筛选）
  const previousVersion = useRef(confirmationVersion);
  useEffect(() => {
    if (previousVersion.current === confirmationVersion) return;
    previousVersion.current = confirmationVersion;
    void load();
  }, [confirmationVersion, load]);

  const items = page?.items ?? [];
  const projectName = new Map(projects.map((p) => [p.id, p.name]));
  // 分组选项：词汇里的分组 + 已加载记录里出现过的词汇外分组（后端新增动作也能筛选）
  const extraGroups = [...new Set(items.map((item) => actionGroup(item.action)))].filter((g) => !AUDIT_GROUPS.includes(g));
  const groupOptions = [...AUDIT_GROUPS, ...extraGroups];

  return (
    <section className="rounded-xl border border-border bg-panel p-5">
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="text-base font-semibold text-ink">{t('audit.title')}</h2>
        <div className="ml-auto flex flex-wrap items-center gap-2">
          <label className="flex items-center gap-1 text-xs text-ink-3">
            {t('audit.filterProject')}
            <select value={projectId} onChange={(e) => setProjectId(e.target.value === '' ? '' : Number(e.target.value))} className={SELECT}>
              <option value="">{t('audit.filterAllProjects')}</option>
              {projects.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}
                </option>
              ))}
            </select>
          </label>
          <label className="flex items-center gap-1 text-xs text-ink-3">
            {t('audit.filterAction')}
            <select value={group} onChange={(e) => setGroup(e.target.value)} className={SELECT}>
              <option value="">{t('audit.filterAllActions')}</option>
              {groupOptions.map((g) => (
                <option key={g} value={g}>
                  {groupLabelKey(g) ? t(`audit.group.${g}`) : g}
                </option>
              ))}
            </select>
          </label>
          <label className="flex items-center gap-1 text-xs text-ink-3">
            {t('audit.filterResult')}
            <select value={result} onChange={(e) => setResult(e.target.value as ResultFilter)} className={SELECT}>
              {RESULT_FILTERS.map((value) => (
                <option key={value} value={value}>
                  {t(`audit.result${value[0].toUpperCase()}${value.slice(1)}`)}
                </option>
              ))}
            </select>
          </label>
          <button type="button" disabled={loading} onClick={() => void load()} className={BUTTON} title={t('common.refresh')}>
            <RefreshCw className={`h-3.5 w-3.5 ${loading ? 'animate-spin' : ''}`} />
            {t('common.refresh')}
          </button>
        </div>
      </div>
      <p className="mt-1 text-xs text-ink-3">{t('audit.hint')}</p>
      {error ? <div className="mt-2 text-sm text-bad">{error}</div> : null}

      {items.length === 0 ? (
        <p className="mt-3 text-sm text-ink-3">{page === null && loading ? t('common.loading') : t('audit.empty')}</p>
      ) : (
        <div className="mt-3 max-h-96 overflow-auto rounded-md border border-border">
          <table className="w-full text-xs">
            <thead className="sticky top-0 bg-raised">
              <tr>
                <th className={TH}>{t('audit.colTime')}</th>
                <th className={TH}>{t('audit.colProject')}</th>
                <th className={TH}>{t('audit.colAction')}</th>
                <th className={TH}>{t('audit.colTarget')}</th>
                <th className={TH}>{t('audit.colResult')}</th>
                <th className={`${TH} min-w-[16rem]`}>{t('audit.colDetail')}</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-border">
              {items.map((item) => {
                const labelKey = actionLabelKey(item.action);
                const entries = detailEntries(item.detail);
                return (
                  <tr key={item.id} className="align-top">
                    <td className="whitespace-nowrap px-2 py-1.5 text-ink-3">{formatTime(item.ts)}</td>
                    <td className="whitespace-nowrap px-2 py-1.5 text-ink-2">{item.project_id === null ? t('audit.global') : (projectName.get(item.project_id) ?? t('audit.project', { id: item.project_id }))}</td>
                    <td className="whitespace-nowrap px-2 py-1.5">
                      <span className="text-ink">{labelKey ? t(labelKey) : item.action}</span>
                      <span className="ml-1.5 font-mono text-ink-3">{item.action}</span>
                    </td>
                    <td className="max-w-[10rem] truncate px-2 py-1.5 font-mono text-ink-2" title={item.target ?? undefined}>{targetText(item)}</td>
                    <td className="px-2 py-1.5">
                      <span className={`rounded-full px-2 py-0.5 text-xs font-medium ${TONE_BADGE[resultTone(item.result)]}`}>{item.result}</span>
                    </td>
                    <td className="px-2 py-1.5 text-ink-2">
                      {entries.length === 0 ? (
                        <span className="text-ink-3">-</span>
                      ) : (
                        <details>
                          <summary className="cursor-pointer select-none break-all hover:text-ink">
                            <ChevronDown className="mr-1 inline h-3 w-3 align-[-2px]" />
                            {entries.slice(0, 3).map(([key, value]) => `${key}=${value}`).join(' · ')}
                            {entries.length > 3 ? ' · …' : ''}
                          </summary>
                          <pre className="mt-1 whitespace-pre-wrap break-all rounded bg-canvas p-2 font-mono text-ink-3">{prettyJson(item.detail)}</pre>
                        </details>
                      )}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
      <div className="mt-2 flex items-center justify-between text-xs text-ink-3">
        <span>{items.length > 0 && page?.nextCursor == null ? t('audit.end') : ''}</span>
        {page?.nextCursor != null ? (
          <button type="button" disabled={loading} onClick={() => void load(page.nextCursor!)} className={BUTTON}>
            {loading ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : null}
            {t('audit.loadMore')}
          </button>
        ) : null}
      </div>
    </section>
  );
}
