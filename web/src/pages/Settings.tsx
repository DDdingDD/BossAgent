// 设置页：模型（ModelForm）· Pi 与环境 · BOSS 直聘登录态（分方向表）· 沟通与浏览器（节流 / CDP / ChromeDriver）· 平台写熔断 · 待核对 · 外观 · 桌面 · 诊断 · 数据与备份 · 页面探针（仅开发构建）· 审计。
// API Key 只在此页的表单中提交，不经其他组件；后端 GET 只回掩码。
// 登录态与熔断镜像来自全局任务流 `/ws/tasks`（切方向 / 任务终结时刷新），不含任何 Cookie 值。

import { useCallback, useEffect, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Download, ExternalLink, FolderOpen, Monitor, Moon, RefreshCw, RotateCw, Sun } from 'lucide-react';
import { api, errorMessage } from '../api';
import { confirmAndAbortStreaming } from '../agentGuard';
import type { useAgentStream } from '../hooks/useAgentStream';
import type { useSettings } from '../hooks/useSettings';
import { isTerminal, type TaskStream } from '../hooks/useTaskStream';
import { LOCALES } from '../i18n';
import { isDesktop } from '../theme';
import type {
  AgentDiagnostics,
  DesktopSettings,
  EnvReport,
  HealthResponse,
  Locale,
  LoginStateView,
  PiStatus,
  Project,
  ThemeMode,
  WorkspacePaths,
} from '../types';
import { ModelForm } from '../components/ModelForm';
import { PageHeader } from '../components/PageHeader';
import { StatusBadge } from '../components/StatusBadge';
import { AttemptReviewList } from '../components/settings/AttemptReviewList';
import { AuditLogViewer } from '../components/settings/AuditLogViewer';
import { confirmationStateVersion } from '../components/settings/auditRefresh';
import { BreakerPanel } from '../components/settings/BreakerPanel';
import { LoginStateTable } from '../components/settings/LoginStateTable';
import { NumberSettingField } from '../components/settings/NumberSettingField';
import { PageProbePanel } from '../components/settings/PageProbePanel';
import { CHROMEDRIVER_PATH_KEY, NUMBER_SETTINGS, buildMessagingPatch, messagingDrafts, type MessagingDrafts } from '../components/settings/settingInputs';
import { ENV_ROW_LABEL_KEYS, envRows, sidecarFileName, type EnvRowState } from '../components/settings/envRows';

/** 检测表状态列的颜色：正常绿 · 需要处理红 · 用不到的中性色。 */
const ENV_ROW_TONE: Record<EnvRowState, string> = { ok: 'text-ok', bad: 'text-bad', skip: 'text-ink-3' };

interface SettingsProps {
  stream: ReturnType<typeof useAgentStream>;
  settings: ReturnType<typeof useSettings>;
  /** 方向列表、当前方向与全局任务流（登录态视图随快照 / 任务终态刷新）。 */
  projects: Project[];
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

export function SettingsPage({ stream, settings, projects, projectId, tasks, onNotice }: SettingsProps) {
  const { t } = useTranslation();
  const status = stream.snapshot?.status ?? 'idle';
  const env = useEnvReport();
  // 任务流里最近进入终态的任务：登录 / 采集结束后各方向的登录态会变，表据此重取
  const terminalTaskId = tasks.task && isTerminal(tasks.task.status) ? tasks.task.id : null;
  const confirmationVersion = confirmationStateVersion(stream.confirmations);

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
        <PiAndEnv settings={settings} status={status} env={env} />
        <BossSection projects={projects} projectId={projectId} loginState={tasks.loginState} terminalTaskId={terminalTaskId} onNotice={onNotice} />
        <MessagingSection settings={settings} env={env} onNotice={onNotice} />
        <Section title={t('settings.sectionBreaker')}>
          <BreakerPanel tasks={tasks} onNotice={onNotice} />
        </Section>
        <Section title={t('settings.sectionAttempts')}>
          <AttemptReviewList projectId={projectId} tasks={tasks} onNotice={onNotice} />
        </Section>
        <Appearance settings={settings} />
        <DesktopSection onMessage={onNotice} />
        <Diagnostics status={status} onNotice={onNotice} confirmationVersion={confirmationVersion} />
        <DataAndBackup onNotice={onNotice} />
        {import.meta.env.DEV ? (
          <Section title={t('settings.sectionProbe')}>
            <PageProbePanel projectId={projectId} loginState={tasks.loginState} />
          </Section>
        ) : null}
        <AuditLogViewer projects={projects} confirmationVersion={confirmationVersion} />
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

/** 环境检测报告（缓存在后端，与 `/api/health` 同源）：「Pi 与环境」分区展示；保存 ChromeDriver 设置后重检。 */
function useEnvReport() {
  const [report, setReport] = useState<EnvReport | null>(null);
  const [checking, setChecking] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    api.env
      .get()
      .then(setReport)
      .catch((e: unknown) => setError(errorMessage(e)));
  }, []);

  const recheck = useCallback(async () => {
    setChecking(true);
    try {
      setReport(await api.env.recheck());
      setError(null);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setChecking(false);
    }
  }, []);

  return { report, checking, error, recheck };
}

type EnvReportState = ReturnType<typeof useEnvReport>;

function PiAndEnv({ settings, status, env }: { settings: ReturnType<typeof useSettings>; status: PiStatus; env: EnvReportState }) {
  const { t } = useTranslation();
  const { report, checking, recheck } = env;
  const [packageDir, setPackageDir] = useState('');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const value = settings.settings?.['pi.package_dir'];
    if (typeof value === 'string') setPackageDir(value);
  }, [settings.settings?.['pi.package_dir']]);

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

  const rows = envRows(report, t);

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
        {rows.map((row) => (
          <li key={row.key} className="flex items-start gap-3 px-3 py-2">
            <span className="w-24 shrink-0 font-medium text-ink">{t(ENV_ROW_LABEL_KEYS[row.key])}</span>
            <span className={`shrink-0 ${ENV_ROW_TONE[row.state]}`}>{row.mark}</span>
            <span className={`min-w-0 flex-1 truncate text-xs text-ink-3 ${row.title ? 'font-mono' : ''}`} title={row.title ?? undefined}>{row.text}</span>
            {row.hint ? <span className="text-xs text-ink-3">{row.hint}</span> : null}
          </li>
        ))}
      </ul>
      {error ?? env.error ? <div className="mt-2 text-sm text-bad">{error ?? env.error}</div> : null}
    </Section>
  );
}

/* ---------- BOSS 直聘：分方向登录状态表（M6，PRD F-09-03） ---------- */

function BossSection({
  projects,
  projectId,
  loginState,
  terminalTaskId,
  onNotice,
}: {
  projects: Project[];
  projectId: number | null;
  loginState: LoginStateView | null;
  terminalTaskId: number | null;
  onNotice: (message: string) => void;
}) {
  const { t } = useTranslation();
  return (
    <Section title={t('settings.sectionBoss')}>
      <LoginStateTable projects={projects} currentId={projectId} live={loginState} terminalTaskId={terminalTaskId} onNotice={onNotice} />
      {loginState?.message ? <p className="mt-2 text-xs text-ink-3">{loginState.message}</p> : null}
    </Section>
  );
}

/* ---------- 沟通与浏览器（节流 / CDP / ChromeDriver，按账号共享） ---------- */

const SAVE_BUTTON = 'rounded-md bg-accent px-3 py-1.5 text-sm font-medium text-white hover:bg-accent-hover disabled:opacity-50';

function MessagingSection({ settings, env, onNotice }: { settings: ReturnType<typeof useSettings>; env: EnvReportState; onNotice: (message: string) => void }) {
  const { t } = useTranslation();
  const stored = settings.settings;
  const savedMin = stored?.[NUMBER_SETTINGS.minIntervalS.key];
  const savedDaily = stored?.[NUMBER_SETTINGS.dailyGreetings.key];
  const savedCdp = stored?.[NUMBER_SETTINGS.cdpPort.key];
  const savedPort = stored?.[NUMBER_SETTINGS.chromedriverPort.key];
  const savedPath = stored?.[CHROMEDRIVER_PATH_KEY];
  // 已保存的键变化（保存后回写、他处修改）时才把输入框重置为已保存值
  const [drafts, setDrafts] = useState<MessagingDrafts>(() => messagingDrafts(stored));
  useEffect(() => {
    setDrafts(messagingDrafts(stored));
  }, [savedMin, savedDaily, savedCdp, savedPort, savedPath]);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const { patch, problems, dirty } = buildMessagingPatch(drafts, stored);
  const invalid = Object.keys(problems).length > 0;

  const save = async () => {
    if (saving || !dirty || invalid) return;
    setSaving(true);
    setError(null);
    try {
      const result = await settings.tryUpdate(patch);
      if (!result.ok) {
        setError(result.error);
        return;
      }
      onNotice(t('settings.messagingSaved'));
      // ChromeDriver 的路径 / 端口参与环境检测：重检并刷新「Pi 与环境」的报告（不需要重启 Pi）
      if (CHROMEDRIVER_PATH_KEY in patch || NUMBER_SETTINGS.chromedriverPort.key in patch) await env.recheck();
    } finally {
      setSaving(false);
    }
  };

  const edit = (field: keyof MessagingDrafts) => (value: string) => setDrafts((current) => ({ ...current, [field]: value }));

  return (
    <Section title={t('settings.sectionMessaging')}>
      <p className="text-xs text-ink-3">{t('settings.messagingScopeNote')}</p>
      <div className="mt-3 grid gap-x-6 gap-y-4 text-sm sm:grid-cols-2 lg:grid-cols-3">
        <NumberSettingField
          label={t('settings.minIntervalS')}
          hint={t('settings.minIntervalSHint')}
          value={drafts.minIntervalS}
          min={NUMBER_SETTINGS.minIntervalS.min}
          max={NUMBER_SETTINGS.minIntervalS.max}
          problem={problems.minIntervalS}
          onChange={edit('minIntervalS')}
        />
        <NumberSettingField
          label={t('settings.dailyGreetings')}
          hint={t('settings.dailyGreetingsHint')}
          value={drafts.dailyGreetings}
          min={NUMBER_SETTINGS.dailyGreetings.min}
          max={NUMBER_SETTINGS.dailyGreetings.max}
          problem={problems.dailyGreetings}
          onChange={edit('dailyGreetings')}
        />
        <NumberSettingField
          label={t('settings.cdpPort')}
          hint={t('settings.cdpPortHint')}
          value={drafts.cdpPort}
          min={NUMBER_SETTINGS.cdpPort.min}
          max={NUMBER_SETTINGS.cdpPort.max}
          problem={problems.cdpPort}
          onChange={edit('cdpPort')}
        />
        <NumberSettingField
          label={t('settings.chromedriverPort')}
          hint={t('settings.chromedriverPortHint')}
          value={drafts.chromedriverPort}
          min={NUMBER_SETTINGS.chromedriverPort.min}
          max={NUMBER_SETTINGS.chromedriverPort.max}
          problem={problems.chromedriverPort}
          onChange={edit('chromedriverPort')}
        />
        <label className="block text-sm sm:col-span-2">
          <span className="mb-1 block text-ink-2">{t('settings.chromedriverPath')}</span>
          <input
            value={drafts.chromedriverPath}
            onChange={(event) => edit('chromedriverPath')(event.target.value)}
            placeholder="chromedriver.exe"
            spellCheck={false}
            className="w-full min-w-0 rounded-md border border-border bg-canvas px-2 py-1.5 font-mono text-sm text-ink"
          />
          <span className="mt-1 block text-xs text-ink-3">{t('settings.chromedriverPathHint')}</span>
        </label>
      </div>
      <div className="mt-4 flex items-center gap-3">
        <button type="button" disabled={saving || !dirty || invalid} onClick={() => void save()} className={SAVE_BUTTON}>
          {saving ? t('common.loading') : t('common.save')}
        </button>
        {!dirty ? <span className="text-xs text-ink-3">{t('settings.messagingUpToDate')}</span> : null}
      </div>
      {error ? <div className="mt-2 text-sm text-bad">{error}</div> : null}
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

function Diagnostics({ status, onNotice, confirmationVersion }: { status: PiStatus; onNotice: (message: string) => void; confirmationVersion: string }) {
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
  }, [load, confirmationVersion]);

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
    { label: 'Node / Pi / Python / Sidecar / Chrome / ChromeDriver', value: health ? `${health.env.node ?? '-'} / ${health.env.pi ?? '-'} / ${health.env.python ?? '-'} / ${sidecarFileName(health.env.worker)} / ${health.env.chrome ?? '-'} / ${health.env.chromedriver ?? '-'}` : '-' },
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

/* ---------- 数据与备份（M6，PRD F-09-05） ---------- */

// 诊断包由后端按白名单组包并逐行打码（ARCH §12.2）；这里只负责触发下载（桌面主进程弹另存对话框）与展示数据目录。
// 备份 = 关闭应用后整体复制数据目录；本页不提供「一键备份」，避免复制到一半的 SQLite。
function DataAndBackup({ onNotice }: { onNotice: (message: string) => void }) {
  const { t } = useTranslation();
  const [paths, setPaths] = useState<WorkspacePaths | null>(null);
  const [exporting, setExporting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    api.workspace
      .paths()
      .then(setPaths)
      .catch((e: unknown) => setError(errorMessage(e)));
  }, []);

  const exportBundle = async () => {
    if (exporting) return;
    setExporting(true);
    setError(null);
    try {
      const name = await api.diagnostics.download();
      onNotice(t('settings.exportDone', { name }));
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setExporting(false);
    }
  };

  const openDataDir = () => {
    if (!window.bossagentDesktop) {
      setError(t('settings.desktopOnly'));
      return;
    }
    window.bossagentDesktop.openPath('').catch((e: unknown) => setError(String(e)));
  };

  const locations = paths
    ? [
        { label: t('settings.pathHome'), value: paths.home },
        { label: t('settings.db'), value: paths.db },
        { label: t('settings.pathProjects'), value: paths.projects },
        { label: t('settings.pathLogs'), value: paths.logs },
        { label: t('settings.pathAgentPi'), value: paths.agent_pi },
      ]
    : [];

  return (
    <Section title={t('settings.sectionData')}>
      <div className="flex flex-wrap items-center gap-2">
        <button
          type="button"
          disabled={exporting}
          onClick={() => void exportBundle()}
          className="inline-flex items-center gap-1 rounded-md border border-border px-2 py-1 text-xs text-ink-2 hover:bg-hover disabled:cursor-not-allowed disabled:opacity-60"
        >
          <Download className={`h-3 w-3 ${exporting ? 'animate-spin' : ''}`} />
          {exporting ? t('settings.exporting') : t('settings.exportDiagnostics')}
        </button>
        <button type="button" onClick={openDataDir} className="inline-flex items-center gap-1 rounded-md border border-border px-2 py-1 text-xs text-ink-2 hover:bg-hover">
          <FolderOpen className="h-3 w-3" />
          {t('settings.openDataDir')}
        </button>
      </div>
      <p className="mt-2 text-xs leading-5 text-ink-3">{t('settings.diagnosticsHint')}</p>
      {locations.length ? (
        <>
          <h3 className="mt-3 text-sm font-medium text-ink">{t('settings.dataLocations')}</h3>
          <dl className="mt-1 grid gap-x-6 gap-y-1 text-sm sm:grid-cols-2">
            {locations.map(({ label, value }) => (
              <div key={label} className="flex items-baseline gap-2">
                <dt className="shrink-0 text-ink-3">{label}</dt>
                <dd className="min-w-0 truncate font-mono text-xs text-ink" title={value}>
                  {value}
                </dd>
              </div>
            ))}
          </dl>
          <p className="mt-2 text-xs leading-5 text-ink-3">{t('settings.backupHint')}</p>
        </>
      ) : null}
      {error ? <div className="mt-2 text-sm text-bad">{error}</div> : null}
    </Section>
  );
}
