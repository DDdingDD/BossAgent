// 任务面板（PRD F-02-04 / F-02-12、§3.1）：底部停靠条——状态 / 进度 / 停止 / 日志（2000 行环形）。
// 数据来自全局 `/ws/tasks`（切方向不中断，AC-02-10）；任务属于别的方向时显示「任务属于：<方向>」。

import { memo, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { ChevronDown, ChevronUp, FolderOpen, ListChecks, LoaderCircle, RefreshCw, ScrollText, Square, UserRoundCheck, X } from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import { isTerminal } from '../hooks/useTaskStream';
import type { TaskStream } from '../hooks/useTaskStream';
import type { LogLine, TaskStatus, TaskView } from '../types';
import { formatTime } from '../util';
import { ConnectionIndicator } from './StatusBadge';

const STATUS_STYLE: Record<TaskStatus, string> = {
  queued: 'bg-raised text-ink-2 border-border status-pulse',
  running: 'bg-accent-soft text-accent border-accent/30 status-pulse',
  stopping: 'bg-warn-soft text-warn border-warn/30 status-pulse',
  stopped: 'bg-raised text-ink-2 border-border',
  done: 'bg-ok-soft text-ok border-ok/30',
  failed: 'bg-bad-soft text-bad border-bad/30',
};

const BAR_COLOR: Record<TaskStatus, string> = {
  queued: 'bg-accent',
  running: 'bg-accent',
  stopping: 'bg-warn',
  stopped: 'bg-ink-3',
  done: 'bg-ok',
  failed: 'bg-bad',
};

const LEVEL_COLOR: Record<string, string> = {
  info: 'text-ink-2',
  warn: 'text-warn',
  error: 'text-bad',
  debug: 'text-ink-3',
};

/** 有本地文案的终态错误码；其余直接显示服务端 message。 */
const ERROR_CODES = new Set([
  'TASK_ORPHANED',
  'LOGIN_TIMEOUT',
  'COOKIE_EXPIRED',
  'VERIFY_PAGE',
  'CHROME_LAUNCH_FAILED',
  'PARSE_ERROR',
  'NETWORK',
  'TIMEOUT',
  'INTERNAL',
  'SIDECAR_EXITED',
  'BOSS_ACCOUNT_MISMATCH',
  'STOP_TIMEOUT',
]);

const BUTTON = 'inline-flex shrink-0 items-center gap-1 rounded-md border border-border bg-raised px-2 py-1 text-xs text-ink-2 hover:bg-hover hover:text-ink disabled:cursor-default disabled:opacity-50';

export function isPartial(task: TaskView): boolean {
  return task.params?.mode === 'process_partial';
}

function elapsedSeconds(task: TaskView, now: number): number {
  const start = task.started_at ? new Date(task.started_at).getTime() : Number.NaN;
  if (Number.isNaN(start)) return 0;
  const end = task.finished_at ? new Date(task.finished_at).getTime() : now;
  if (Number.isNaN(end)) return 0;
  return Math.max(0, Math.round((end - start) / 1000));
}

function formatDuration(seconds: number): string {
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  const text = `${String(minutes).padStart(2, '0')}:${String(seconds % 60).padStart(2, '0')}`;
  return hours > 0 ? `${hours}:${text}` : text;
}

/** 采集：新增 / 上限；登录与断点续采没有可度量的总量（续采只在批次结束时发一次进度）。 */
function progressRatio(task: TaskView): number | null {
  if (task.kind !== 'collection' || isPartial(task)) return null;
  if (task.status === 'done') return 1;
  const target = task.params?.limits?.max_jobs;
  return typeof target === 'number' && target > 0 ? Math.min(1, task.progress.added / target) : null;
}

const LogRow = memo(function LogRow({ line }: { line: LogLine }) {
  const tag = line.keyword ? `${line.keyword}${line.city ? ` · ${line.city}` : ''}` : '';
  return (
    <div className="flex gap-2 whitespace-pre-wrap break-all">
      <span className="shrink-0 text-ink-3">{line.ts.slice(11, 19)}</span>
      <span className={`w-8 shrink-0 uppercase ${LEVEL_COLOR[line.level] ?? 'text-ink-2'}`}>{line.level}</span>
      {tag ? <span className="shrink-0 rounded bg-raised px-1 text-ink-3">{tag}</span> : null}
      <span className="min-w-0 flex-1 text-ink">{line.message}</span>
    </div>
  );
});

export function TaskPanel({ stream, projectId }: { stream: TaskStream; projectId: number | null }) {
  const { t } = useTranslation();
  const { task, lines, connection, stopping } = stream;
  const [open, setOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [now, setNow] = useState(() => Date.now());
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const stickRef = useRef(true);

  const running = task !== null && !isTerminal(task.status);
  const taskId = task?.id ?? null;

  // 运行中每秒刷新耗时
  useEffect(() => {
    if (!running) return undefined;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [running]);

  // 新任务开始 → 展开日志；用户收起后直到下一个任务再展开
  useEffect(() => {
    if (running) setOpen(true);
    setError(null);
  }, [taskId, running]);

  // 新行到达时贴底滚动（用户向上翻看时不打扰）
  useEffect(() => {
    const el = scrollRef.current;
    if (el && open && stickRef.current) el.scrollTop = el.scrollHeight;
  }, [lines, open]);

  if (!task) return null;

  const partial = isPartial(task);
  const foreign = projectId !== null && task.project_id !== projectId;
  const { progress, stats } = task;
  const ingest = stats?.ingest;
  const numbers = {
    collected: stats?.collected ?? progress.collected,
    added: stats?.added ?? progress.added,
    inserted: ingest?.inserted ?? progress.inserted,
    updated: ingest?.updated ?? progress.updated,
    rejected: ingest?.rejected ?? progress.rejected,
  };
  const code = task.error_code ?? '';
  const errorDetail = task.error_message ? `（${task.error_message}）` : '';

  let title: string;
  let Icon: LucideIcon;
  if (task.kind === 'login') {
    title = t('task.kind.login');
    Icon = UserRoundCheck;
  } else if (partial) {
    title = t('task.kind.processPartial');
    Icon = RefreshCw;
  } else {
    title = t('task.kind.collection');
    Icon = ListChecks;
  }

  let summary: string;
  if (task.status === 'failed') {
    summary = (ERROR_CODES.has(code) ? t(`task.error.${code}`) : code) + errorDetail;
  } else if (task.status === 'queued') {
    summary = t('task.queued');
  } else if (task.kind === 'login') {
    summary =
      task.status === 'done'
        ? t('task.login.done', { expires: formatTime(stats?.cookie_expires_at ?? null) })
        : task.status === 'stopped'
          ? t('task.login.stopped')
          : t('task.login.waiting');
  } else if (running) {
    summary = partial
      ? t('task.partial.running', { pending: task.params?.pending_details ?? 0 })
      : progress.keyword_total === 0 && progress.collected === 0
        ? t('task.collect.preparing')
        : t('task.collect.progress', {
            keyword: `${progress.keyword_index}/${progress.keyword_total}`,
            city: `${progress.city_index}/${progress.city_total}`,
            collected: progress.collected,
            added: progress.added,
          });
  } else if (partial) {
    const remaining = stats?.pending_details ?? 0;
    summary =
      task.status === 'stopped'
        ? t('task.partial.stopped', numbers)
        : remaining > 0
          ? t('task.partial.doneWithRemaining', { ...numbers, remaining })
          : t('task.partial.done', numbers);
  } else {
    summary = task.status === 'stopped' ? t('task.collect.stopped', numbers) : t('task.collect.done', numbers);
  }

  const ratio = progressRatio(task);
  const indeterminate = running && ratio === null && task.kind !== 'collection';

  const stop = async () => {
    setError(null);
    const message = await stream.stop();
    if (message) setError(t('task.stopFailed', { message }));
  };

  const openLogFile = () => {
    if (task.log_path) window.bossagentDesktop?.openPath(task.log_path).catch((e: unknown) => setError(String(e)));
  };

  return (
    <section className="app-no-drag shrink-0 border-t border-border bg-panel">
      <div className="flex h-9 items-center gap-2 px-3 text-xs">
        <Icon className="h-3.5 w-3.5 shrink-0 text-ink-3" />
        <span className="shrink-0 font-medium text-ink">{title}</span>
        <span className={`shrink-0 rounded-full border px-2 py-0.5 font-medium ${STATUS_STYLE[task.status] ?? STATUS_STYLE.running}`}>
          {t(`task.status.${task.status}`)}
        </span>
        {foreign ? <span className="shrink-0 text-ink-3">{t('task.belongsTo', { name: task.project_name })}</span> : null}
        <span className={`min-w-0 flex-1 truncate ${task.status === 'failed' ? 'text-bad' : 'text-ink-2'}`} title={summary}>
          {summary}
        </span>
        {error ? <span className="max-w-xs shrink-0 truncate text-bad">{error}</span> : null}
        {connection !== 'open' ? <ConnectionIndicator state={connection} /> : null}
        <span className="shrink-0 tabular-nums text-ink-3">{formatDuration(elapsedSeconds(task, now))}</span>
        {running ? (
          <button
            type="button"
            onClick={() => void stop()}
            disabled={stopping || task.status === 'stopping'}
            className={`${BUTTON} border-bad/40 text-bad hover:bg-bad-soft hover:text-bad`}
            title={t('task.stopHint')}
          >
            {task.status === 'stopping' ? <LoaderCircle className="h-3 w-3 animate-spin" /> : <Square className="h-3 w-3 fill-current" />}
            {task.status === 'stopping' ? t('task.status.stopping') : t('task.stop')}
          </button>
        ) : null}
        <button type="button" onClick={() => setOpen(!open)} className={BUTTON}>
          <ScrollText className="h-3 w-3" />
          {t('task.logs', { n: lines.length })}
          {open ? <ChevronDown className="h-3 w-3" /> : <ChevronUp className="h-3 w-3" />}
        </button>
        {task.log_path && window.bossagentDesktop ? (
          <button type="button" onClick={openLogFile} className={BUTTON} title={task.log_path}>
            <FolderOpen className="h-3 w-3" />
          </button>
        ) : null}
        {running ? null : (
          <button type="button" onClick={() => stream.dismiss()} className={BUTTON} title={t('common.close')}>
            <X className="h-3 w-3" />
          </button>
        )}
      </div>

      {/* 细进度条：登录 / 断点续采为不确定态 */}
      {task.kind === 'login' ? (
        indeterminate ? <div className="h-0.5 bg-accent status-pulse" /> : null
      ) : (
        <div className="h-0.5 bg-raised">
          <div
            className={`h-full transition-[width] duration-500 ${BAR_COLOR[task.status] ?? 'bg-accent'} ${indeterminate ? 'w-1/3 status-pulse' : ''}`}
            style={indeterminate ? undefined : { width: `${(ratio ?? (running ? 0 : 1)) * 100}%` }}
          />
        </div>
      )}

      {open ? (
        <div
          ref={scrollRef}
          onScroll={(event) => {
            const el = event.currentTarget;
            stickRef.current = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
          }}
          className="h-56 overflow-y-auto border-t border-border bg-canvas px-3 py-2 font-mono text-xs leading-5"
        >
          {lines.length === 0 ? <div className="text-ink-3">{t('task.noLogs')}</div> : lines.map((line) => <LogRow key={line.n} line={line} />)}
        </div>
      ) : null}
    </section>
  );
}
