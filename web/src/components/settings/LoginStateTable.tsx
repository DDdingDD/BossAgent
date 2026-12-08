// 分方向登录状态表（M6，PRD F-09-03；ARCH §12.5）：每个方向一行——状态、Cookie 到期、建议刷新时间、Chrome 实例、该方向的「登录」。
// 当前方向用 `/ws/tasks` 的实时视图（任务终态会刷新）；其余方向在挂载 / 方向列表变化 / 任务终态时并行 `GET /api/login-state?project_id=`。
// 不含任何 Cookie 值；登录复用 LoginDialog（桌面端应用内扫码按方向提交）。

import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { LoaderCircle, UserRoundCheck } from 'lucide-react';
import { api, errorMessage } from '../../api';
import type { LoginStateView, Project } from '../../types';
import { formatTime } from '../../util';
import { LoginDialog } from '../LoginDialog';
import { LoginStatusBadge } from '../StatusBadge';
import { boundAccount, mergeLoginStates, refreshRecommendedAt, type FetchedLoginState } from './loginRows';

interface LoginStateTableProps {
  projects: Project[];
  currentId: number | null;
  /** 当前方向的实时视图（`tasks.loginState`）。 */
  live: LoginStateView | null;
  /** 任务流里最近进入终态的任务 id：变化即重取其余方向（登录 / 采集结束会刷新 Cookie 到期时间）。 */
  terminalTaskId: number | null;
  onNotice: (message: string) => void;
}

const BUTTON = 'inline-flex items-center gap-1 rounded-md border border-border bg-raised px-2.5 py-1 text-xs font-medium text-ink-2 hover:bg-hover hover:text-ink disabled:cursor-not-allowed disabled:opacity-50';
const TH = 'px-2 py-1.5 text-left text-xs font-medium text-ink-3';

export function LoginStateTable({ projects, currentId, live, terminalTaskId, onNotice }: LoginStateTableProps) {
  const { t } = useTranslation();
  const [fetched, setFetched] = useState<Record<number, FetchedLoginState>>({});
  const [loading, setLoading] = useState(false);
  const [loginFor, setLoginFor] = useState<number | null>(null);

  const projectKey = projects.map((p) => p.id).join(',');
  useEffect(() => {
    const others = projects.filter((p) => p.id !== currentId).map((p) => p.id);
    if (others.length === 0) {
      setFetched({});
      setLoading(false);
      return undefined;
    }
    let cancelled = false;
    setLoading(true);
    void Promise.all(
      others.map(async (id) => {
        try {
          const value: FetchedLoginState = { state: await api.loginState(id) };
          return [id, value] as const;
        } catch (e) {
          const value: FetchedLoginState = { error: errorMessage(e) };
          return [id, value] as const;
        }
      }),
    ).then((entries) => {
      if (cancelled) return;
      setFetched(Object.fromEntries(entries));
      setLoading(false);
    });
    return () => {
      cancelled = true;
    };
    // `projectKey` 覆盖方向的增删；`terminalTaskId` 覆盖任务终态
  }, [projectKey, currentId, terminalTaskId]);

  const rows = mergeLoginStates(projects, currentId, live, fetched);
  const account = boundAccount(rows);
  const dialogRow = loginFor !== null ? rows.find((row) => row.projectId === loginFor) ?? null : null;

  return (
    <>
      <p className="text-xs text-ink-3">{t('settings.login.tableHint')}</p>
      <p className="mt-1 text-sm text-ink-2">
        {account !== null ? t('settings.login.unifiedAccount', { id: account }) : <span className="text-ink-3">{t('settings.login.unifiedAccountMissing')}</span>}
      </p>
      <div className="mt-3 overflow-x-auto rounded-md border border-border">
        <table className="w-full min-w-[40rem] text-sm">
          <thead className="bg-raised/60">
            <tr>
              <th className={TH}>{t('settings.login.colProject')}</th>
              <th className={TH}>{t('settings.login.colStatus')}</th>
              <th className={TH}>{t('settings.login.colCookie')}</th>
              <th className={TH}>{t('settings.login.colRefreshAt')}</th>
              <th className={TH}>{t('settings.login.colBrowser')}</th>
              <th className={`${TH} w-24`} />
            </tr>
          </thead>
          <tbody className="divide-y divide-border">
            {rows.map((row) => {
              const state = row.state;
              const refreshAt = refreshRecommendedAt(state?.cookie_expires_at);
              const browser = state?.browser ?? null;
              const browserText = !browser
                ? t('settings.login.browserNone')
                : browser.running
                  ? t('settings.login.browserRunning', { port: browser.port, pid: browser.pid })
                  : t('settings.login.browserStale', { port: browser.port });
              return (
                <tr key={row.projectId} className={row.isCurrent ? 'bg-accent-soft/40' : ''}>
                  <td className="px-2 py-1.5 text-ink">
                    <span className="font-medium">{row.name}</span>
                    {row.isCurrent ? <span className="ml-2 rounded-full bg-accent-soft px-1.5 py-0.5 text-xs text-accent">{t('settings.login.currentTrack')}</span> : null}
                  </td>
                  <td className="px-2 py-1.5">
                    {row.error ? (
                      <span className="text-xs text-bad" title={row.error}>{t('settings.login.loadFailed')}</span>
                    ) : state ? (
                      <LoginStatusBadge status={state.status} label={t(`settings.login.status.${state.status}`, { defaultValue: state.status })} />
                    ) : (
                      <span className="inline-flex items-center gap-1 text-xs text-ink-3">{loading ? <LoaderCircle className="h-3 w-3 animate-spin" /> : null}{loading ? t('common.loading') : '-'}</span>
                    )}
                  </td>
                  <td className="px-2 py-1.5 text-ink-2">{formatTime(state?.cookie_expires_at)}</td>
                  <td className={`px-2 py-1.5 ${state?.status === 'refresh_recommended' || state?.status === 'expired' ? 'text-warn' : 'text-ink-2'}`}>{refreshAt ? formatTime(refreshAt) : '-'}</td>
                  <td className="px-2 py-1.5 text-xs text-ink-2">{browserText}</td>
                  <td className="px-2 py-1.5 text-right">
                    <button type="button" onClick={() => setLoginFor(row.projectId)} className={BUTTON}>
                      <UserRoundCheck className="h-3.5 w-3.5" />
                      {t('settings.login.loginFor')}
                    </button>
                  </td>
                </tr>
              );
            })}
            {rows.length === 0 ? (
              <tr>
                <td colSpan={6} className="px-2 py-3 text-center text-xs text-ink-3">
                  {t('settings.login.noProject')}
                </td>
              </tr>
            ) : null}
          </tbody>
        </table>
      </div>
      {dialogRow ? (
        <LoginDialog
          projectId={dialogRow.projectId}
          loginState={dialogRow.state}
          onClose={() => setLoginFor(null)}
          onStarted={() => {
            setLoginFor(null);
            onNotice(t('login.started'));
          }}
        />
      ) : null}
    </>
  );
}
