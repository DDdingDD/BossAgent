// 分方向登录状态表（M6，PRD F-09-03；ARCH §12.5）：全应用统一 BOSS 账号，各方向独立的 Cookie 到期时间与建议刷新时间。
// 当前方向的登录态用 `/ws/tasks` 快照里的实时视图（任务终态会刷新），其余方向用 `GET /api/login-state?project_id=` 的并行请求结果。
// 纯函数，不发请求；视图里不含任何 Cookie 值。

import type { LoginStateView, Project } from '../../types';

/** 与后端 `REFRESH_RECOMMENDED_SECS`（`zhipin/cookies.rs`，3 天）一致：距到期不超过它即「建议刷新」。 */
export const REFRESH_RECOMMENDED_MS = 3 * 24 * 60 * 60 * 1000;

/** 其余方向的请求结果：成功是视图，失败是错误文案（方向已删除 / 后端不可用）。 */
export type FetchedLoginState = { state: LoginStateView } | { error: string };

export interface LoginRow {
  projectId: number;
  name: string;
  isCurrent: boolean;
  /** 当前方向：实时视图（尚未到达时为 null）；其余方向：REST 结果，请求中或失败为 null。 */
  state: LoginStateView | null;
  /** 该行请求失败时的错误文案。 */
  error: string | null;
}

/** 建议刷新时间 = Cookie 到期前 3 天（ISO）；没有或无法解析的到期时间 → null。 */
export function refreshRecommendedAt(expiresAt: string | null | undefined): string | null {
  if (!expiresAt) return null;
  const ms = new Date(expiresAt).getTime();
  return Number.isNaN(ms) ? null : new Date(ms - REFRESH_RECOMMENDED_MS).toISOString();
}

/** 把方向列表、实时视图与其余方向的 REST 结果拼成表行；顺序沿用方向列表，列表外的结果忽略。 */
export function mergeLoginStates(
  projects: Pick<Project, 'id' | 'name'>[],
  currentId: number | null,
  live: LoginStateView | null,
  fetched: Record<number, FetchedLoginState>,
): LoginRow[] {
  return projects.map((project) => {
    const isCurrent = project.id === currentId;
    if (isCurrent) {
      // 实时视图只属于服务端当前方向：project_id 不符（切换窗口里的旧视图）视为尚未到达
      return { projectId: project.id, name: project.name, isCurrent: true, state: live?.project_id === project.id ? live : null, error: null };
    }
    const result = fetched[project.id];
    return { projectId: project.id, name: project.name, isCurrent: false, state: result && 'state' in result ? result.state : null, error: result && 'error' in result ? result.error : null };
  });
}

/** 统一账号文案参数：任一视图带绑定的账号即取之（账号是全局的，各行一致）；没有 → null。 */
export function boundAccount(rows: LoginRow[]): number | null {
  for (const row of rows) {
    if (row.state?.account_bound && row.state.account_id != null) return row.state.account_id;
  }
  return null;
}
