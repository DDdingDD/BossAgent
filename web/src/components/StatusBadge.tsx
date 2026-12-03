// Pi 状态徽章（ARCH §6.9）与 WS 连接指示。

import { useTranslation } from 'react-i18next';
import type { PiStatus } from '../types';
import type { ConnectionState } from '../hooks/useAgentStream';

const STATUS_STYLE: Record<PiStatus, string> = {
  idle: 'bg-raised text-ink-2 border-border',
  spawning: 'bg-accent-soft text-accent border-accent/30 status-pulse',
  ready: 'bg-ok-soft text-ok border-ok/30',
  no_model: 'bg-warn-soft text-warn border-warn/30',
  streaming: 'bg-accent-soft text-accent border-accent/30 status-pulse',
  switching: 'bg-accent-soft text-accent border-accent/30 status-pulse',
  crashed: 'bg-bad-soft text-bad border-bad/30',
  stopping: 'bg-raised text-ink-3 border-border',
};

export function StatusBadge({ status }: { status: PiStatus }) {
  const { t } = useTranslation();
  return (
    <span className={`inline-flex items-center gap-1.5 rounded-full border px-2 py-0.5 text-xs font-medium ${STATUS_STYLE[status] ?? STATUS_STYLE.idle}`}>
      <span className="h-1.5 w-1.5 rounded-full bg-current" />
      {t(`status.${status}`)}
    </span>
  );
}

const CONNECTION_DOT: Record<ConnectionState, string> = {
  open: 'bg-ok',
  connecting: 'bg-warn status-pulse',
  reconnecting: 'bg-warn status-pulse',
  closed: 'bg-bad',
};

export function ConnectionIndicator({ state }: { state: ConnectionState }) {
  const { t } = useTranslation();
  return (
    <span className={`inline-flex items-center gap-1.5 text-xs text-ink-3`} title={t(`connection.${state}`)}>
      <span className={`h-1.5 w-1.5 rounded-full ${CONNECTION_DOT[state]}`} />
      {t(`connection.${state}`)}
    </span>
  );
}
