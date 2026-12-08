// 审计日志查看器的展示逻辑（M6，PRD F-09-06；ARCH §9.2）：动作分组与本地化键、结果色调、目标与 detail 摘要。纯函数，不发请求。
// detail 在服务端写入前已脱敏（`audit::sanitize`），这里只做展示。

import type { Tone } from '../../messaging/write';
import type { AuditItem } from '../../types';

/** 审计动作词汇：`backend/src` 各处 `audit.record(...)` / `AUDIT_*` 的动作名；分组 = 第一个 `.` 之前的部分。 */
export const AUDIT_ACTIONS = [
  'app.stop',
  'app.stop.request',
  'project.create',
  'project.switch',
  'project.rename',
  'project.config.update',
  'project.delete',
  'settings.update',
  'breaker.reset',
  'pi.started',
  'pi.stopped',
  'pi.crashed',
  'pi.prompt',
  'pi.abort',
  'pi.model.set',
  'pi.session.new',
  'pi.session.switch',
  'pi.extension_error',
  'pi.provider.upsert',
  'pi.provider.remove',
  'pi.config.import',
  'session.rename',
  'session.delete',
  'confirmation.issue',
  'confirmation.approve',
  'confirmation.reject',
  'confirmation.consume',
  'confirmation.expire',
  'account.bind',
  'account.mismatch',
  'task.stop.request',
  'task.orphaned',
  'collection.start',
  'collection.process_partial',
  'chrome.cleanup',
  'chromedriver.cleanup',
  'page.probe',
  'profile.item.create',
  'profile.item.confirm',
  'profile.item.update',
  'profile.item.reject',
  'profile.item.merge',
  'profile.item.split',
  'profile.rescore',
  'resume.upload',
  'suggestion.save',
  'suggestion.decide',
  'suggestion.rebind',
  'tailored.save',
  'tailored.update',
  'candidate.set',
  'candidate.remove',
  'agent.assessment.save',
  'conversation.sync',
  'conversation.sync_all',
  'platform.write',
  'attempt.reconciled',
  'attempt.resolve',
  'interview.create',
  'interview.finish',
  'interview.abort',
  'interview.action',
  'interview.to_suggestions',
  'diagnostics.export',
] as const;

const KNOWN_ACTIONS: ReadonlySet<string> = new Set(AUDIT_ACTIONS);

/** 分组列表（按词汇里的出现顺序），用作「动作」筛选的选项。 */
export const AUDIT_GROUPS: string[] = AUDIT_ACTIONS.reduce<string[]>((groups, action) => {
  const group = actionGroup(action);
  if (!groups.includes(group)) groups.push(group);
  return groups;
}, []);

/** 动作的分组：第一个 `.` 之前的部分；没有 `.` 就是整个动作名。 */
export function actionGroup(action: string): string {
  const dot = action.indexOf('.');
  return dot > 0 ? action.slice(0, dot) : action;
}

/** 已知动作的文案键（`audit.action.<动作名，"." 换成 "_">`——扁平键，避免 `app.stop` 与 `app.stop.request` 共用路径）；词汇外返回 null。 */
export function actionLabelKey(action: string): string | null {
  return KNOWN_ACTIONS.has(action) ? `audit.action.${action.replaceAll('.', '_')}` : null;
}

/** 分组的文案键（`audit.group.<分组>`）；词汇外的分组返回 null。 */
export function groupLabelKey(group: string): string | null {
  return AUDIT_GROUPS.includes(group) ? `audit.group.${group}` : null;
}

/** 结果色调：ok 绿 · error 红 · 其余弱化。 */
export function resultTone(result: string | null | undefined): Tone {
  if (result === 'ok') return 'ok';
  if (result === 'error') return 'bad';
  return 'muted';
}

/** 目标文案：有 `target` 用 `target`，否则 `-`（方向另有列）。 */
export function targetText(item: Pick<AuditItem, 'target'>): string {
  return item.target && item.target.trim() !== '' ? item.target : '-';
}

function entryValue(value: unknown): string {
  if (value === null) return 'null';
  if (typeof value === 'string') return value;
  if (typeof value === 'object') return JSON.stringify(value);
  return String(value);
}

/** detail 的「键 = 值」条目（对象 / 数组压成 JSON 串），按键名排序，便于稳定展示。 */
export function detailEntries(detail: Record<string, unknown> | null | undefined): [string, string][] {
  if (!detail) return [];
  return Object.keys(detail)
    .sort()
    .map((key) => [key, entryValue(detail[key])]);
}

/** detail 一行摘要：前 `max` 条用「 · 」连接，更多时末尾加省略号；没有 detail 返回 null。 */
export function detailSummary(detail: Record<string, unknown> | null | undefined, max = 3): string | null {
  const entries = detailEntries(detail);
  if (entries.length === 0) return null;
  const shown = entries.slice(0, max).map(([key, value]) => `${key}=${value}`);
  return entries.length > max ? `${shown.join(' · ')} · …` : shown.join(' · ');
}

/** 结果筛选选项（REST `result` 精确匹配；空串 = 不过滤）。 */
export const RESULT_FILTERS = ['all', 'ok', 'error'] as const;
export type ResultFilter = (typeof RESULT_FILTERS)[number];

export function resultFilterParam(filter: ResultFilter): string | undefined {
  return filter === 'all' ? undefined : filter;
}
