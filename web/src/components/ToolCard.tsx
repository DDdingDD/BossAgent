// 工具调用卡片：tool_execution_* 驱动的状态 + BossAgent MCP 信封结果（含"需要确认"提示）。

import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Check, ChevronDown, LoaderCircle, ShieldAlert, X } from 'lucide-react';
import type { ToolRun } from '../hooks/useAgentStream';
import { prettyJson } from '../util';

interface ToolCardProps {
  run?: ToolRun;
  /** toolCall 块中的名称（历史消息可能没有对应 run）。 */
  name?: string;
  args?: unknown;
}

/** `mcp__bossagent__get_project` → `bossagent · get_project`。 */
function displayToolName(name: string): string {
  const match = /^mcp__([^_]+)__(.+)$/.exec(name);
  return match ? `${match[1]} · ${match[2]}` : name;
}

export function ToolCard({ run, name, args }: ToolCardProps) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const toolName = displayToolName(run?.toolName ?? name ?? '');
  const status = run?.status ?? 'done';
  const isError = status === 'error';
  const envelope = run?.envelope;
  const needsConfirmation = envelope?.details?.requiresConfirmation === true;
  const resultText = envelope ? prettyJson(needsConfirmation ? envelope.details?.preview ?? envelope.details : envelope.ok ? envelope.data : envelope.details ?? envelope.message) : prettyJson(run?.result ?? null);

  const tone = isError && !needsConfirmation ? 'border-bad/40 bg-bad-soft/40' : needsConfirmation ? 'border-warn/40 bg-warn-soft/50' : 'border-border bg-raised/60';

  return (
    <div className={`rounded-lg border text-sm ${tone}`}>
      <button type="button" onClick={() => setOpen((v) => !v)} className="flex w-full items-center gap-2 px-3 py-2 text-left app-no-drag">
        <span className={`flex h-5 w-5 items-center justify-center rounded-full ${isError && !needsConfirmation ? 'bg-bad text-white' : needsConfirmation ? 'bg-warn text-white' : 'bg-ok text-white'}`}>
          {status === 'running' ? <LoaderCircle className="h-3 w-3 animate-spin" /> : isError && !needsConfirmation ? <X className="h-3 w-3" /> : needsConfirmation ? <ShieldAlert className="h-3 w-3" /> : <Check className="h-3 w-3" />}
        </span>
        <span className="font-mono text-[13px] text-ink">{toolName}</span>
        <span className={`text-xs ${isError && !needsConfirmation ? 'text-bad' : needsConfirmation ? 'text-warn' : 'text-ink-3'}`}>
          {status === 'running' ? t('tool.running') : needsConfirmation ? t('tool.needsConfirmation') : isError ? t('tool.error') : t('tool.done')}
          {run?.durationMs !== undefined ? ` · ${t('tool.duration', { ms: run.durationMs })}` : ''}
        </span>
        <ChevronDown className={`ml-auto h-4 w-4 text-ink-3 transition-transform ${open ? 'rotate-180' : ''}`} />
      </button>
      {open && (
        <div className="space-y-2 border-t border-border/60 px-3 py-2">
          {args !== undefined || run?.args !== undefined ? (
            <div>
              <div className="mb-1 text-xs text-ink-3">{t('tool.args')}</div>
              <pre className="overflow-x-auto rounded bg-panel/80 p-2 font-mono text-xs text-ink-2">{prettyJson(run?.args ?? args)}</pre>
            </div>
          ) : null}
          {run && run.status !== 'running' ? (
            <div>
              <div className="mb-1 text-xs text-ink-3">{t('tool.result')}</div>
              <pre className="max-h-64 overflow-auto rounded bg-panel/80 p-2 font-mono text-xs text-ink-2">{resultText}</pre>
            </div>
          ) : null}
        </div>
      )}
    </div>
  );
}
