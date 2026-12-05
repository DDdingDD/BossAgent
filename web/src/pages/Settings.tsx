// 设置页：模型（ModelForm）· Pi 与环境 · BOSS 直聘登录态 · 平台写熔断 · 待核对 · 外观 · 桌面 · 诊断 · 页面探针（仅开发构建）· 审计。
// API Key 只在此页的表单中提交，不经其他组件；后端 GET 只回掩码。
// 登录态与熔断镜像来自全局任务流 `/ws/tasks`（切方向 / 任务终结时刷新），不含任何 Cookie 值。

import { useCallback, useEffect, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { ExternalLink, Monitor, Moon, RefreshCw, RotateCw, Sun, UserRoundCheck } from 'lucide-react';
import { api, errorMessage } from '../api';
import { confirmAndAbortStreaming } from '../agentGuard';
import type { useAgentStream } from '../hooks/useAgentStream';
import type { useSettings } from '../hooks/useSettings';
import type { TaskStream } from '../hooks/useTaskStream';
import { LOCALES } from '../i18n';
import { isDesktop } from '../theme';
import type { AgentDiagnostics, AuditItem, DesktopSettings, EnvReport, EnvToolReport, HealthResponse, Locale, LoginStateView, PiStatus, ThemeMode } from '../types';
import { formatTime, prettyJson } from '../util';
import { LoginDialog } from '../components/LoginDialog';
import { ModelForm } from '../components/ModelForm';
import { PageHeader } from '../components/PageHeader';
import { LoginStatusBadge, StatusBadge } from '../components/StatusBadge';
import { AttemptReviewList } from '../components/settings/AttemptReviewList';
import { BreakerPanel } from '../components/settings/BreakerPanel';
import { PageProbePanel } from '../components/settings/PageProbePanel';

interface SettingsProps {
  stream: ReturnType<typeof useAgentStream>;
  settings: ReturnType<typeof useSettings>;
  /** 当前方向与全局任务流（登录态视图随快照 / 任务终态刷新）。 */
  projectId: number | null;
  tasks: TaskStream;
  onNotice: (message: string) => void;
}

const THEMES: { value: ThemeMode; icon: typeof Sun }[] = [
  { value: 'light', icon: Sun },
  { value: 'dark', icon: Moon },
  { value: 'system', icon: Monitor },
];

const READY_LIKE: PiStatus[] = ['ready', 'no_model'];

export function SettingsPage({ stream, settings, projectId, tasks, onNotice }: SettingsProps) {
  const { t } = useTranslation();
  const status = stream.snapshot?.status ?? 'idle';

  // Pi 回到稳定态（provider 保存 → 重启）时让 ModelForm 重新拉取 provider / 模型列表
  const [statusVersion, setStatusVersion] = useState(0);
  const previousStatusRef = useRef<PiStatus | null>(null);
  useEffect(() => {
    const previous = previousStatusRef.current;
    previousStatusRef.current = status;
    if (previous !== null && previous !== status && READY_LIKE.includes(status)) setStatusVersion((v) => v + 1);
  }, [status]);

  return (
    <div className="flex h-full flex-col">
      <PageHeader title={t('settings.title')} />
      <div className="min-h-0 flex-1 space-y-4 overflow-y-auto p-6">
        {settings.error ? <div className="rounded-lg border border-bad/40 bg-bad-soft px-4 py-2 text-sm text-bad">{settings.error}</div> : null}
        <ModelForm status={stream.snapshot?.status ?? null} statusVersion={statusVersion} onMessage={onNotice} />
        <PiAndEnv settings={settings} status={status} />
        <BossSection settings={settings} projectId={projectId} loginState={tasks.loginState} onNotice={onNotice} />
        <Section title={t('settings.sectionBreaker')}>
          <BreakerPanel tasks={tasks} onNotice={onNotice} />
        </Section>
        <Section title={t('settings.sectionAttempts')}>
          <AttemptReviewList projectId={projectId} tasks={tasks} onNotice={onNotice} />
        </Section>
        <Appearance settings={settings} />
        <DesktopSection onMessage={onNotice} />
        <Diagnostics status={status} onNotice={onNotice} confirmationCount={Object.keys(stream.confirmations).length} />
        {import.meta.env.DEV ? (
          <Section title={t('settings.sectionProbe')}>
            <PageProbePanel projectId={projectId} loginState={tasks.loginState} />
          </Section>
        ) : null}
        <AuditTable confirmationCount={Object.keys(stream.confirmations).length} />
      </div>
    </div>
  );
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="rounded-xl border border-border bg-panel p-5">
      <h2 className="text-base font-semibold text-ink">{title}</h2>
      <div className="mt-3">{children}</div>
    </section>
  );
}

/* ---------- Pi 与环境 ---------- */

function PiAndEnv({ settings, status }: { settings: ReturnType<typeof useSettings>; status: PiStatus }) {
  const { t } = useTranslation();
  const [packageDir, setPackageDir] = useState('');
  const [saving, setSaving] = useState(false);
  const [report, setReport] = useState<EnvReport | null>(null);
  const [checking, setChecking] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const value = settings.settings?.['pi.package_dir'];
    if (typeof value === 'string') setPackageDir(value);
  }, [settings.settings?.['pi.package_dir']]);

  const loadEnv = async () => {
    try {
      setReport(await api.env.get());
    } catch (e) {
      setError(errorMessage(e));
    }
  };

  useEffect(() => {
    void loadEnv();
  }, []);

  const recheck = async () => {
    setChecking(true);
    try {
      setReport(await api.env.recheck());
      setError(null);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setChecking(false);
    }
  };

  const savePackageDir = async () => {
    if (saving) return;
    setSaving(true);
    setError(null);
    try {
      if (!(await confirmAndAbortStreaming(status, t('common.interruptStreamingConfirm')))) return;
      const ok = await settings.update({ 'pi.package_dir': packageDir.trim() });
      if (ok) void recheck();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setSaving(false);
    }
  };

  const rows: { label: string; tool: EnvToolReport }[] = [
    { label: t('settings.envNode'), tool: report?.node ?? { found: false } },
    { label: t('settings.envPi'), tool: report?.pi ?? { found: false } },
    { label: t('settings.envPython'), tool: report?.python ?? { found: false } },
    { label: t('settings.envChrome'), tool: report?.chrome ?? { found: false } },
    { label: t('settings.envChromedriver'), tool: report?.chromedriver ?? { found: false } },
  ];

  return (
    <Section title={t('settings.sectionPi')}>
      <label className="block max-w-2xl text-sm">
        <span className="mb-1 block text-ink-2">{t('settings.piPackageDir')}</span>
        <div className="flex gap-2">
          <input value={packageDir} onChange={(event) => setPackageDir(event.target.value)} placeholder="npm root -g" className="min-w-0 flex-1 rounded-md border border-border bg-canvas px-2 py-1.5 font-mono text-sm text-ink" />
          <button type="button" disabled={saving} onClick={() => void savePackageDir()} className="rounded-md bg-accent px-3 py-1.5 text-sm font-medium text-white hover:bg-accent-hover disabled:opacity-50">
            {saving ? t('common.loading') : t('common.save')}
          </button>
        </div>
        <span className="mt-1 block text-xs text-ink-3">{t('settings.piPackageDirHint')}</span>
      </label>

      <div className="mt-4 flex items-center gap-3">
        <span className="text-sm font-medium text-ink-2">{t('settings.health')}</span>
        {report ? (
          <span className={`rounded-full px-2 py-0.5 text-xs ${report.all_ok ? 'bg-ok-soft text-ok' : 'bg-warn-soft text-warn'}`}>{report.all_ok ? t('settings.running') : t('common.retry')}</span>
        ) : null}
        <button type="button" disabled={checking} onClick={() => void recheck()} className="inline-flex items-center gap-1 rounded-md border border-border px-2 py-1 text-xs text-ink-2 hover:bg-hover">
          <RefreshCw className={`h-3 w-3 ${checking ? 'animate-spin' : ''}`} />
          {t('settings.recheck')}
        </button>
      </div>
      <ul className="mt-2 divide-y divide-border rounded-md border border-border text-sm">
        {rows.map(({ label, tool }) => (
          <li key={label} className="flex items-start gap-3 px-3 py-2">
            <span className="w-24 shrink-0 font-medium text-ink">{label}</span>
            <span className={`shrink-0 ${tool.found ? 'text-ok' : 'text-bad'}`}>{tool.found ? tool.version ?? '✓' : '✗'}</span>
            <span className="min-w-0 flex-1 truncate font-mono text-xs text-ink-3" title={tool.path}>{tool.path ?? tool.hint ?? ''}</span>
            {tool.hint && tool.path ? <span className="text-xs text-ink-3">{tool.hint}</span> : null}
          </li>
        ))}
      </ul>
      {error ? <div className="mt-2 text-sm text-bad">{error}</div> : null}
    </Section>
  );
}

/* ---------- BOSS 直聘 ---------- */

const DEFAULT_CDP_PORT = 9333;

function BossSection({ settings, projectId, loginState, onNotice }: { settings: ReturnType<typeof useSettings>; projectId: number | null; loginState: LoginStateView | null; onNotice: (message: string) => void }) {
  const { t } = useTranslation();
  const [loginOpen, setLoginOpen] = useState(false);
  const [port, setPort] = useState('');
  const [savingPort, setSavingPort] = useState(false);
  const [portError, setPortError] = useState<string | null>(null);

  const savedPort = settings.settings?.['cdp.port'];
  useEffect(() => {
    setPort(typeof savedPort === 'number' ? String(savedPort) : String(DEFAULT_CDP_PORT));
  }, [savedPort]);

  const savePort = async () => {
    if (savingPort) return;
    setSavingPort(true);
    setPortError(null);
    try {
      if (await settings.update({ 'cdp.port': Number(port) })) onNotice(t('settings.cdpPortSaved'));
    } catch (e) {
      setPortError(errorMessage(e));
    } finally {
      setSavingPort(false);
    }
  };

  const browser = loginState?.browser ?? null;
  const status = loginState?.status ?? null;
  const browserText = !browser
    ? t('settings.login.browserNone')
    : browser.running
      ? t('settings.login.browserRunning', { port: browser.port, pid: browser.pid })
      : t('settings.login.browserStale', { port: browser.port });

  const rows: { label: string; value: ReactNode }[] = [
    { label: t('settings.login.statusLabel'), value: status ? <LoginStatusBadge status={status} label={t(`settings.login.status.${status}`)} /> : '-' },
    { label: t('settings.login.account'), value: loginState?.account_bound && loginState.account_id != null ? `#${loginState.account_id}` : t('settings.login.accountUnbound') },
    { label: t('settings.login.cookieExpiry'), value: formatTime(loginState?.cookie_expires_at) },
    { label: t('settings.login.cookieBucket'), value: loginState ? (loginState.cookie_in_memory ? t('settings.login.inMemory') : t('settings.login.notInMemory')) : '-' },
    { label: t('settings.login.browser'), value: browserText },
  ];

  return (
    <Section title={t('settings.sectionBoss')}>
      <dl className="grid gap-x-6 gap-y-2 text-sm sm:grid-cols-2 lg:grid-cols-3">
        {rows.map(({ label, value }) => (
          <div key={label} className="flex items-baseline gap-2">
            <dt className="shrink-0 text-ink-3">{label}</dt>
            <dd className="min-w-0 text-ink">{value}</dd>
          </div>
        ))}
      </dl>
      {loginState?.message ? <p className="mt-2 text-xs text-ink-3">{loginState.message}</p> : null}

      <div className="mt-4 flex flex-wrap items-start gap-6">
        <label className="block text-sm">
          <span className="mb-1 block text-ink-2">{t('settings.cdpPort')}</span>
          <div className="flex gap-2">
            <input
              type="number"
              min={1024}
              max={65535}
              step={1}
              value={port}
              onChange={(event) => setPort(event.target.value)}
              className="w-28 rounded-md border border-border bg-canvas px-2 py-1.5 font-mono text-sm text-ink"
            />
            <button type="button" disabled={savingPort} onClick={() => void savePort()} className="rounded-md bg-accent px-3 py-1.5 text-sm font-medium text-white hover:bg-accent-hover disabled:opacity-50">
              {savingPort ? t('common.loading') : t('common.save')}
            </button>
          </div>
          <span className="mt-1 block text-xs text-ink-3">{t('settings.cdpPortHint')}</span>
        </label>
        <div className="text-sm">
          <span className="mb-1 block text-ink-2">{t('settings.login.reloginTitle')}</span>
          <button
            type="button"
            disabled={projectId === null}
            onClick={() => setLoginOpen(true)}
            title={projectId === null ? t('settings.login.noProject') : undefined}
            className="inline-flex items-center gap-1 rounded-md bg-accent px-3 py-1.5 text-sm font-medium text-white hover:bg-accent-hover disabled:cursor-default disabled:opacity-50"
          >
            <UserRoundCheck className="h-4 w-4" />
            {t('settings.login.relogin')}
          </button>
          <span className="mt-1 block text-xs text-ink-3">{t('settings.login.reloginHint')}</span>
        </div>
      </div>
      {portError ? <div className="mt-2 text-sm text-bad">{portError}</div> : null}
      {loginOpen && projectId !== null ? (
        <LoginDialog projectId={projectId} loginState={loginState} onClose={() => setLoginOpen(false)} onStarted={() => { setLoginOpen(false); onNotice(t('login.started')); }} />
      ) : null}
    </Section>
  );
}

/* ---------- 外观 ---------- */

function Appearance({ settings }: { settings: ReturnType<typeof useSettings> }) {
  const { t } = useTranslation();
  return (
    <Section title={t('settings.sectionAppearance')}>
      <div className="flex flex-wrap items-center gap-6">
        <div className="flex items-center gap-2 text-sm">
          <span className="text-ink-2">{t('settings.theme')}</span>
          <div className="flex overflow-hidden rounded-md border border-border">
            {THEMES.map(({ value, icon: Icon }) => (
              <button
                key={value}
                type="button"
                onClick={() => void settings.setTheme(value)}
                className={`flex items-center gap-1.5 px-3 py-1.5 text-sm ${settings.theme === value ? 'bg-accent-soft text-accent' : 'text-ink-2 hover:bg-hover'}`}
              >
                <Icon className="h-3.5 w-3.5" />
                {t(`settings.theme${value.charAt(0).toUpperCase()}${value.slice(1)}`)}
              </button>
            ))}
          </div>
        </div>
        <label className="flex items-center gap-2 text-sm">
          <span className="text-ink-2">{t('settings.language')}</span>
          <select value={settings.locale} onChange={(event) => void settings.update({ 'ui.locale': event.target.value as Locale })} className="rounded-md border border-border bg-canvas px-2 py-1.5 text-ink">
            {LOCALES.map((locale) => (
              <option key={locale} value={locale}>{locale === 'zh-CN' ? '简体中文' : 'English'}</option>
            ))}
          </select>
        </label>
      </div>
    </Section>
  );
}

/* ---------- 桌面 ---------- */

function DesktopSection({ onMessage }: { onMessage: (message: string) => void }) {
  const { t } = useTranslation();
  const [desktop, setDesktop] = useState<DesktopSettings | null>(null);

  const load = useCallback(async () => {
    if (!isDesktop()) return;
    try {
      setDesktop(await window.bossagentDesktop!.getSettings());
    } catch (e) {
      onMessage(errorMessage(e));
    }
  }, [onMessage]);

  useEffect(() => {
    void load();
  }, [load]);

  if (!isDesktop()) return <Section title={t('settings.sectionDesktop')}><p className="text-sm text-ink-3">{t('settings.desktopOnly')}</p></Section>;

  const toggle = async (key: 'openAtLogin' | 'startMinimized' | 'keepRunningInTray', value: boolean) => {
    const next = { openAtLogin: desktop?.openAtLogin ?? false, startMinimized: desktop?.startMinimized ?? false, keepRunningInTray: desktop?.keepRunningInTray ?? false, [key]: value };
    try {
      setDesktop(await window.bossagentDesktop!.setSettings(next));
    } catch (e) {
      onMessage(errorMessage(e));
    }
  };

  const items: { key: 'openAtLogin' | 'startMinimized' | 'keepRunningInTray'; label: string }[] = [
    { key: 'openAtLogin', label: t('settings.openAtLogin') },
    { key: 'startMinimized', label: t('settings.startMinimized') },
    { key: 'keepRunningInTray', label: t('settings.keepRunningInTray') },
  ];

  return (
    <Section title={t('settings.sectionDesktop')}>
      <ul className="space-y-2">
        {items.map(({ key, label }) => (
          <li key={key} className="flex items-center gap-2 text-sm text-ink-2">
            <input type="checkbox" checked={desktop?.[key] ?? false} onChange={(event) => void toggle(key, event.target.checked)} />
            {label}
          </li>
        ))}
      </ul>
    </Section>
  );
}

/* ---------- 诊断 ---------- */

function Diagnostics({ status, onNotice, confirmationCount }: { status: PiStatus; onNotice: (message: string) => void; confirmationCount: number }) {
  const { t } = useTranslation();
  const [health, setHealth] = useState<HealthResponse | null>(null);
  const [diagnostics, setDiagnostics] = useState<AgentDiagnostics | null>(null);
  const [restarting, setRestarting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      const [h, d] = await Promise.all([api.health(), api.agent.diagnostics()]);
      setHealth(h);
      setDiagnostics(d);
      setError(null);
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load, confirmationCount]);

  const restart = async () => {
    if (restarting) return;
    setRestarting(true);
    setError(null);
    try {
      if (!(await confirmAndAbortStreaming(status, t('common.interruptStreamingConfirm')))) return;
      onNotice(t('settings.restarting'));
      await api.agent.restart();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setRestarting(false);
    }
  };

  const openModelsDir = () => {
    window.bossagentDesktop?.openPath('agent/pi').catch((e) => setError(String(e)));
  };

  // ChromeDriver 一行：运行中带端口与版本（沿用外部实例时标注），未运行时带上最近一次的失败原因
  const driver = health?.chromedriver;
  const chromedriverText = !driver
    ? '-'
    : driver.running
      ? `${t('settings.chromedriverRunning', { port: driver.port ?? '-', version: driver.version ?? '-' })}${driver.owned ? '' : t('settings.chromedriverExternal')}`
      : `${t('settings.chromedriverStopped')}${driver.error ? ` · ${driver.error}` : ''}`;

  const facts: { label: string; value: string }[] = [
    { label: t('settings.db'), value: health?.db ?? '-' },
    { label: t('settings.piStatus'), value: diagnostics ? t(`status.${diagnostics.status}`) : '-' },
    { label: t('settings.version'), value: diagnostics?.version ?? '-' },
    { label: t('settings.pid'), value: diagnostics?.pid != null ? String(diagnostics.pid) : '-' },
    { label: t('settings.protocolErrors'), value: String(diagnostics?.protocol_errors ?? 0) },
    { label: t('settings.sidecar'), value: health ? (health.sidecar.running ? `${t('settings.running')} · PID ${health.sidecar.pid ?? '-'}` : t('settings.notRunning')) : '-' },
    { label: 'Node / Pi / Python / Chrome / ChromeDriver', value: health ? `${health.env.node ?? '-'} / ${health.env.pi ?? '-'} / ${health.env.python ?? '-'} / ${health.env.chrome ?? '-'} / ${health.env.chromedriver ?? '-'}` : '-' },
    { label: t('settings.chromedriver'), value: chromedriverText },
  ];

  return (
    <Section title={t('settings.sectionDiagnostics')}>
      <div className="flex flex-wrap items-center gap-2">
        <StatusBadge status={status} />
        <button type="button" onClick={() => void load()} className="inline-flex items-center gap-1 rounded-md border border-border px-2 py-1 text-xs text-ink-2 hover:bg-hover">
          <RefreshCw className="h-3 w-3" />
          {t('common.refresh')}
        </button>
        <button type="button" disabled={restarting} onClick={() => void restart()} className="inline-flex items-center gap-1 rounded-md border border-border px-2 py-1 text-xs text-ink-2 hover:bg-hover">
          <RotateCw className={`h-3 w-3 ${restarting ? 'animate-spin' : ''}`} />
          {t('settings.restartPi')}
        </button>
        <button type="button" onClick={openModelsDir} className="inline-flex items-center gap-1 rounded-md border border-border px-2 py-1 text-xs text-ink-2 hover:bg-hover">
          <ExternalLink className="h-3 w-3" />
          {t('settings.openModelsDir')}
        </button>
      </div>
      <dl className="mt-3 grid gap-x-6 gap-y-1 text-sm sm:grid-cols-2 lg:grid-cols-3">
        {facts.map(({ label, value }) => (
          <div key={label} className="flex items-baseline gap-2">
            <dt className="shrink-0 text-ink-3">{label}</dt>
            <dd className="min-w-0 truncate font-mono text-xs text-ink">{value}</dd>
          </div>
        ))}
      </dl>
      {diagnostics?.stderr_tail?.length ? (
        <pre className="mt-3 max-h-40 overflow-auto rounded bg-panel p-2 font-mono text-xs text-ink-2">{diagnostics.stderr_tail.join('\n')}</pre>
      ) : null}
      {error ? <div className="mt-2 text-sm text-bad">{error}</div> : null}
    </Section>
  );
}

/* ---------- 审计 ---------- */

function AuditTable({ confirmationCount }: { confirmationCount: number }) {
  const { t } = useTranslation();
  const [items, setItems] = useState<AuditItem[]>([]);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      setItems(await api.audit.list(50));
      setError(null);
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load, confirmationCount]);

  return (
    <Section title={t('settings.sectionAudit')}>
      <div className="flex justify-end">
        <button type="button" onClick={() => void load()} className="inline-flex items-center gap-1 rounded-md border border-border px-2 py-1 text-xs text-ink-2 hover:bg-hover">
          <RefreshCw className="h-3 w-3" />
          {t('common.refresh')}
        </button>
      </div>
      {items.length === 0 ? (
        <p className="mt-2 text-sm text-ink-3">{t('settings.auditEmpty')}</p>
      ) : (
        <div className="mt-2 max-h-72 overflow-auto rounded-md border border-border">
          <table className="w-full text-xs">
            <thead className="sticky top-0 bg-raised text-left text-ink-3">
              <tr>
                <th className="px-2 py-1.5 font-medium">ts</th>
                <th className="px-2 py-1.5 font-medium">action</th>
                <th className="px-2 py-1.5 font-medium">target</th>
                <th className="px-2 py-1.5 font-medium">result</th>
                <th className="px-2 py-1.5 font-medium">detail</th>
              </tr>
            </thead>
            <tbody>
              {items.map((item) => (
                <tr key={item.id} className="border-t border-border align-top">
                  <td className="whitespace-nowrap px-2 py-1.5 font-mono text-ink-3">{item.ts}</td>
                  <td className="whitespace-nowrap px-2 py-1.5 font-mono text-ink">{item.action}</td>
                  <td className="px-2 py-1.5 font-mono text-ink-2">{item.target ?? '-'}</td>
                  <td className={`px-2 py-1.5 ${item.result === 'ok' ? 'text-ok' : 'text-bad'}`}>{item.result}</td>
                  <td className="max-w-md px-2 py-1.5 font-mono text-ink-3"><pre className="whitespace-pre-wrap break-all">{item.detail ? prettyJson(item.detail) : '-'}</pre></td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {error ? <div className="mt-2 text-sm text-bad">{error}</div> : null}
    </Section>
  );
}
