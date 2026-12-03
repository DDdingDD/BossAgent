// 对话页（F-04-01…08）：消息列表 · 确认卡片 · 输入框；NoModel 门控与崩溃提示。

import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { AlertTriangle, RefreshCw, X } from 'lucide-react';
import { api, errorMessage } from '../api';
import { confirmAndAbortStreaming } from '../agentGuard';
import type { useAgentStream } from '../hooks/useAgentStream';
import type { useProjects } from '../hooks/useProjects';
import type { PiStatus, Ticket } from '../types';
import { ChatInput } from '../components/ChatInput';
import { ConfirmationCard } from '../components/ConfirmationCard';
import { MessageList } from '../components/MessageList';
import { ConnectionIndicator, StatusBadge } from '../components/StatusBadge';

interface ChatProps {
  stream: ReturnType<typeof useAgentStream>;
  projects: ReturnType<typeof useProjects>;
  onOpenSettings: () => void;
  onNotice: (message: string) => void;
}

const sleep = (ms: number) => new Promise((resolve) => window.setTimeout(resolve, ms));
const WAITABLE_STATUSES: PiStatus[] = ['spawning', 'streaming', 'stopping', 'switching'];

type ReadyWaitFailure = { ok: false; reason: 'timeout' | 'unavailable'; detail?: string };
type ReadyWaitResult = { ok: true } | ReadyWaitFailure;

export function Chat({ stream, projects, onOpenSettings, onNotice }: ChatProps) {
  const { t } = useTranslation();
  const { snapshot, messages, pendingMessage, toolRuns, confirmations, connection } = stream;
  const status = snapshot?.status ?? 'idle';
  const ready = status === 'ready';
  const canSend = ready && connection === 'open';
  const [error, setError] = useState<string | null>(null);
  const [commands, setCommands] = useState<{ name: string; description: string }[]>([]);
  const [busyTicket, setBusyTicket] = useState<string | null>(null);
  const [restarting, setRestarting] = useState(false);

  useEffect(() => {
    if (!ready) return;
    api.agent
      .commands()
      .then(setCommands)
      .catch(() => setCommands([]));
  }, [ready, snapshot?.session?.id]);

  useEffect(() => {
    if (!stream.resyncNotice) return;
    onNotice(t(`chat.${stream.resyncNotice}`));
    stream.clearNotice();
  }, [stream.resyncNotice, onNotice, stream.clearNotice, t]);

  // 确认票据被消费（工具真正执行）后刷新方向列表——create_project 可能新增了方向
  const consumedRef = useRef(new Set<string>());
  useEffect(() => {
    for (const ticket of Object.values(confirmations)) {
      if (ticket.status === 'consumed' && !consumedRef.current.has(ticket.id)) {
        consumedRef.current.add(ticket.id);
        void projects.reload();
      }
    }
  }, [confirmations, projects.reload]);

  const send = useCallback(
    async (text: string) => {
      if (!canSend) return;
      setError(null);
      try {
        await api.agent.prompt(text);
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [canSend],
  );

  const restart = async () => {
    if (restarting) return;
    setRestarting(true);
    setError(null);
    try {
      if (!(await confirmAndAbortStreaming(status, t('common.interruptStreamingConfirm')))) return;
      await api.agent.restart();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setRestarting(false);
    }
  };

  const placeholder = !projects.projectId
    ? t('project.none')
    : status === 'no_model'
      ? t('chat.placeholderNoModel')
      : status === 'streaming'
        ? t('chat.placeholderBusy')
        : !ready
          ? t('chat.placeholderNotReady')
          : t('chat.placeholder');

  /** 只在 Pi 明确 Ready 后允许通知；超时、异常与不可恢复状态都必须阻断 prompt。 */
  const waitForReady = async (): Promise<ReadyWaitResult> => {
    for (let i = 0; i < 20; i += 1) {
      try {
        const snap = await api.agent.state();
        if (snap.status === 'ready') return { ok: true };
        if (!WAITABLE_STATUSES.includes(snap.status)) return { ok: false, reason: 'unavailable', detail: t(`status.${snap.status}`) };
      } catch (e) {
        return { ok: false, reason: 'unavailable', detail: errorMessage(e) };
      }
      await sleep(300);
    }
    return { ok: false, reason: 'timeout' };
  };

  const readyFailureReason = (result: ReadyWaitFailure) =>
    result.reason === 'timeout'
      ? t('chat.readyWaitTimeout')
      : t('chat.readyWaitUnavailable', { detail: result.detail ?? t('chat.placeholderNotReady') });

  /** approved 票据只补发通知，不再次 approve；失败保留票据状态并允许用户手动重试。 */
  const notifyApproved = async (ticket: Ticket) => {
    onNotice(t('chat.waitingReady'));
    const waited = await waitForReady();
    if (!waited.ok) {
      setError(t('chat.approvedWaitFailed', { reason: readyFailureReason(waited) }));
      return;
    }
    try {
      await api.agent.prompt(t('chat.approvedPrompt', { id: ticket.id, action: ticket.action }));
    } catch (e) {
      setError(t('chat.approvedNotifyFailed', { message: errorMessage(e) }));
    }
  };

  const approve = async (ticket: Ticket) => {
    if (busyTicket) return;
    setBusyTicket(ticket.id);
    setError(null);
    try {
      await api.confirmations.approve(ticket.id);
      await notifyApproved(ticket);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusyTicket(null);
    }
  };

  const retryApproved = async (ticket: Ticket) => {
    if (busyTicket) return;
    setBusyTicket(ticket.id);
    setError(null);
    try {
      await notifyApproved(ticket);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusyTicket(null);
    }
  };

  const reject = async (ticket: Ticket) => {
    if (busyTicket) return;
    setBusyTicket(ticket.id);
    setError(null);
    try {
      await api.confirmations.reject(ticket.id, 'user_rejected');
      const waited = await waitForReady();
      if (!waited.ok) {
        setError(t('chat.rejectedWaitFailed', { reason: readyFailureReason(waited) }));
        return;
      }
      try {
        await api.agent.prompt(t('chat.rejectedPrompt', { id: ticket.id, action: ticket.action }));
      } catch (e) {
        setError(t('chat.rejectedNotifyFailed', { message: errorMessage(e) }));
      }
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusyTicket(null);
    }
  };

  const tickets = Object.values(confirmations).sort((a, b) => a.expires_at.localeCompare(b.expires_at));
  const pendingTickets = tickets.filter((ticket) => ticket.status !== 'consumed');

  if (!projects.projectId) {
    return (
      <div className="flex h-full flex-col">
        <Header projectLabel={projects.current?.name ?? null} stream={stream} />
        {projects.loading ? <div className="flex flex-1 items-center justify-center text-sm text-ink-3">{t('common.loading')}</div> : <NoProject onCreate={projects.create} />}
      </div>
    );
  }

  return (
    <div className="flex h-full flex-col">
      <Header projectLabel={projects.current?.name ?? null} stream={stream} />

      {status === 'no_model' ? (
        <div className="mx-6 mt-3 flex items-start gap-3 rounded-lg border border-warn/40 bg-warn-soft px-4 py-3 text-sm">
          <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-warn" />
          <div className="flex-1">
            <div className="font-medium text-ink">{t('chat.noModelTitle')}</div>
            <div className="text-ink-2">{t('chat.noModelBody')}</div>
          </div>
          <button type="button" onClick={onOpenSettings} className="rounded-md bg-accent px-3 py-1.5 text-sm font-medium text-white hover:bg-accent-hover">
            {t('chat.goToSettings')}
          </button>
        </div>
      ) : null}

      {status === 'crashed' ? (
        <div className="mx-6 mt-3 rounded-lg border border-bad/40 bg-bad-soft px-4 py-3 text-sm">
          <div className="flex items-center gap-2">
            <AlertTriangle className="h-4 w-4 shrink-0 text-bad" />
            <span className="font-medium text-ink">{t('chat.crashedTitle')}</span>
            <button
              type="button"
              disabled={restarting}
              onClick={() => void restart()}
              className="ml-auto inline-flex items-center gap-1 rounded-md border border-border bg-panel px-2 py-1 text-xs text-ink-2 hover:bg-hover"
            >
              <RefreshCw className={`h-3 w-3 ${restarting ? 'animate-spin' : ''}`} />
              {t('chat.restart')}
            </button>
          </div>
          {snapshot?.error ? <div className="mt-1 text-ink-2">{snapshot.error}</div> : null}
          {snapshot?.stderr_tail?.length ? (
            <pre className="mt-2 max-h-32 overflow-auto rounded bg-panel/80 p-2 font-mono text-xs text-ink-2">{snapshot.stderr_tail.join('\n')}</pre>
          ) : null}
        </div>
      ) : null}

      {error ? (
        <div className="mx-6 mt-3 flex items-start gap-2 rounded-lg border border-bad/40 bg-bad-soft px-4 py-2 text-sm text-bad">
          <span className="flex-1 break-words">{error}</span>
          <button type="button" onClick={() => setError(null)} className="p-0.5 hover:text-ink" title={t('common.close')}>
            <X className="h-4 w-4" />
          </button>
        </div>
      ) : null}

      <div className="min-h-0 flex-1">
        <MessageList messages={messages} pendingMessage={pendingMessage} toolRuns={toolRuns} emptyText={t('chat.empty')} />
      </div>

      {pendingTickets.length > 0 ? (
        <div className="mx-6 mb-2 max-h-72 space-y-2 overflow-y-auto">
          {pendingTickets.map((ticket) => (
            <ConfirmationCard
              key={ticket.id}
              ticket={ticket}
              busy={busyTicket === ticket.id}
              disabled={busyTicket !== null}
              onApprove={approve}
              onReject={reject}
              onRetry={retryApproved}
            />
          ))}
        </div>
      ) : null}

      <div className="px-6 pb-4">
        <ChatInput
          disabled={!canSend}
          placeholder={placeholder}
          streaming={status === 'streaming'}
          commands={commands}
          onSend={(text) => void send(text)}
          onStop={() => api.agent.abort().catch((e) => setError(errorMessage(e)))}
        />
      </div>
    </div>
  );
}

function Header({ projectLabel, stream }: { projectLabel: string | null; stream: ReturnType<typeof useAgentStream> }) {
  const { t } = useTranslation();
  const { snapshot } = stream;
  return (
    <header className="app-drag flex h-10 shrink-0 items-center gap-3 border-b border-border bg-panel px-4 pr-36">
      <div className="app-no-drag flex min-w-0 items-center gap-2 text-sm">
        <span className="truncate font-medium text-ink">{projectLabel ?? t('project.none')}</span>
        {snapshot ? <StatusBadge status={snapshot.status} /> : null}
        {snapshot?.model ? <span className="truncate text-xs text-ink-3">{snapshot.model.name || `${snapshot.model.provider}/${snapshot.model.id}`}</span> : null}
        {snapshot?.health_tools !== undefined ? <span className="text-xs text-ink-3">· {t('settings.healthTools')} {snapshot.health_tools}</span> : null}
      </div>
      <div className="app-no-drag ml-auto">
        <ConnectionIndicator state={stream.connection} />
      </div>
    </header>
  );
}

function NoProject({ onCreate }: { onCreate: (name: string) => Promise<boolean> }) {
  const { t } = useTranslation();
  const [name, setName] = useState('');
  const [busy, setBusy] = useState(false);
  const submit = async () => {
    const trimmed = name.trim();
    if (!trimmed || busy) return;
    setBusy(true);
    const ok = await onCreate(trimmed);
    setBusy(false);
    if (ok) setName('');
  };
  return (
    <div className="flex flex-1 items-center justify-center p-6">
      <div className="w-full max-w-md rounded-xl border border-border bg-panel p-6 shadow-sm">
        <h2 className="text-base font-semibold text-ink">{t('project.none')}</h2>
        <p className="mt-1 text-sm text-ink-2">{t('project.createHint')}</p>
        <div className="mt-4 flex gap-2">
          <input
            value={name}
            onChange={(event) => setName(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Enter') void submit();
            }}
            placeholder={t('project.namePlaceholder')}
            className="min-w-0 flex-1 rounded-md border border-border bg-canvas px-3 py-2 text-sm text-ink placeholder:text-ink-3"
          />
          <button type="button" disabled={!name.trim() || busy} onClick={() => void submit()} className="rounded-md bg-accent px-4 py-2 text-sm font-medium text-white hover:bg-accent-hover disabled:opacity-50">
            {t('project.create')}
          </button>
        </div>
      </div>
    </div>
  );
}
