// 工具调用卡片：tool_execution_* 驱动的状态 + BossAgent MCP 信封结果（含"需要确认"提示）。
// 标题行下的一行摘要来自 agent/toolSummary.ts（M2 的简历 / 档案 / 候选工具；其余工具不显示）。

import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Check, ChevronDown, LoaderCircle, ShieldAlert, X } from 'lucide-react';
import { displayToolName, toolSummary } from '../agent/toolSummary';
import type { ToolRun } from '../hooks/useAgentStream';
import { prettyJson } from '../util';

const DISPLAY_LIMIT_BYTES = 20 * 1024;
const utf8 = new TextEncoder();
const utf8Decoder = new TextDecoder();

/** 工具参数 / 结果最多展示 20 KB；按 UTF-8 字节截断且去掉末尾不完整的码点。 */
function truncateForDisplay(text: string): { text: string; truncated: boolean } {
  const bytes = utf8.encode(text);
  if (bytes.length <= DISPLAY_LIMIT_BYTES) return { text, truncated: false };
  const prefix = utf8Decoder.decode(bytes.slice(0, DISPLAY_LIMIT_BYTES)).replace(/�+$/u, '');
  return { text: prefix, truncated: true };
}

interface ToolCardProps {
  run?: ToolRun;
  /** toolCall 块中的名称（历史消息可能没有对应 run）。 */
  name?: string;
  args?: unknown;
}

export function ToolCard({ run, name, args }: ToolCardProps) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const rawName = run?.toolName ?? name ?? '';
  const toolName = displayToolName(rawName);
  const status = run?.status ?? 'done';
  const isError = status === 'error';
  const envelope = run?.envelope;
  const needsConfirmation = envelope?.details?.requiresConfirmation === true;
  const summary = toolSummary({ toolName: rawName, status, args: run?.args ?? args, envelope }, (key, options) => t(key, options));
  const resultText = envelope ? prettyJson(needsConfirmation ? envelope.details?.preview ?? envelope.details : envelope.ok ? envelope.data : envelope.details ?? envelope.message) : prettyJson(run?.result ?? null);
  const resultDisplay = truncateForDisplay(resultText);
  const argsDisplay = truncateForDisplay(prettyJson(run?.args ?? args));

  const tone = isError && !needsConfirmation ? 'border-bad/40 bg-bad-soft/40' : needsConfirmation ? 'border-warn/40 bg-warn-soft/50' : 'border-border bg-raised/60';

  return (
    <div className={`rounded-lg border text-sm ${tone}`}>
      <button type="button" onClick={() => setOpen((v) => !v)} className="flex w-full items-start gap-2 px-3 py-2 text-left app-no-drag">
        <span className={`mt-px flex h-5 w-5 shrink-0 items-center justify-center rounded-full ${isError && !needsConfirmation ? 'bg-bad text-white' : needsConfirmation ? 'bg-warn text-white' : 'bg-ok text-white'}`}>
          {status === 'running' ? <LoaderCircle className="h-3 w-3 animate-spin" /> : isError && !needsConfirmation ? <X className="h-3 w-3" /> : needsConfirmation ? <ShieldAlert className="h-3 w-3" /> : <Check className="h-3 w-3" />}
        </span>
        <span className="min-w-0 flex-1">
          <span className="flex items-center gap-2">
            <span className="font-mono text-[13px] text-ink">{toolName}</span>
            <span className={`text-xs ${isError && !needsConfirmation ? 'text-bad' : needsConfirmation ? 'text-warn' : 'text-ink-3'}`}>
              {status === 'running' ? t('tool.running') : needsConfirmation ? t('tool.needsConfirmation') : isError ? t('tool.error') : t('tool.done')}
              {run?.durationMs !== undefined ? ` · ${t('tool.duration', { ms: run.durationMs })}` : ''}
            </span>
            <ChevronDown className={`ml-auto h-4 w-4 shrink-0 text-ink-3 transition-transform ${open ? 'rotate-180' : ''}`} />
          </span>
          {summary ? <span className="mt-0.5 block truncate text-xs text-ink-2">{summary}</span> : null}
        </span>
      </button>
      {open && (
        <div className="space-y-2 border-t border-border/60 px-3 py-2">
          {args !== undefined || run?.args !== undefined ? (
            <div>
              <div className="mb-1 text-xs text-ink-3">{t('tool.args')}</div>
              <pre className="overflow-x-auto rounded bg-panel/80 p-2 font-mono text-xs text-ink-2">{argsDisplay.text}</pre>
              {argsDisplay.truncated ? <div className="mt-1 text-xs text-warn">{t('tool.truncated')}</div> : null}
            </div>
          ) : null}
          {run && run.status !== 'running' ? (
            <div>
              <div className="mb-1 text-xs text-ink-3">{t('tool.result')}</div>
              <pre className="max-h-64 overflow-auto rounded bg-panel/80 p-2 font-mono text-xs text-ink-2">{resultDisplay.text}</pre>
              {resultDisplay.truncated ? <div className="mt-1 text-xs text-warn">{t('tool.truncated')}</div> : null}
            </div>
          ) : null}
        </div>
      )}
    </div>
  );
}
