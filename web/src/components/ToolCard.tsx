// 工具调用卡片：tool_execution_* 驱动的状态 + BossAgent MCP 信封结果（含"需要确认"提示）。
// 标题行下的一行摘要来自 agent/toolSummary.ts（M2 / M3 的简历 / 档案 / 候选 / 建议 / 定制简历工具；其余工具不显示）。
// `data-tool-call-id` 是「查看来源消息」的跳转锚点；保存建议草案成功后提供「去审阅」，保存定制简历成功后提供「打开定制简历」。

import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { ArrowRight, Check, ChevronDown, LoaderCircle, ShieldAlert, X } from 'lucide-react';
import { displayToolName, toolSummary } from '../agent/toolSummary';
import type { ToolRun } from '../hooks/useAgentStream';
import { savedSuggestionFromRun, type SavedSuggestion } from '../resumes/suggestions';
import { savedTailoredFromRun } from '../resumes/tailored';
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
  /** 被定位时的高亮（从档案卡片「查看来源消息」跳过来）。 */
  highlighted?: boolean;
  /** 保存建议草案成功 →「去审阅」。 */
  onOpenReview?: (target: SavedSuggestion) => void;
  /** 保存定制简历成功 →「打开定制简历」。 */
  onOpenTailored?: (resumeId: number) => void;
}

export function ToolCard({ run, name, args, highlighted, onOpenReview, onOpenTailored }: ToolCardProps) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const rawName = run?.toolName ?? name ?? '';
  const toolName = displayToolName(rawName);
  const status = run?.status ?? 'done';
  const isError = status === 'error';
  const envelope = run?.envelope;
  // 两阶段预览的标记在信封顶层（ARCH §9.4）
  const needsConfirmation = envelope?.requiresConfirmation === true;
  const summary = toolSummary({ toolName: rawName, status, args: run?.args ?? args, envelope }, (key, options) => t(key, options));
  const resultText = envelope ? prettyJson(needsConfirmation ? envelope.preview ?? envelope.details : envelope.ok ? envelope.data : envelope.details ?? envelope.message) : prettyJson(run?.result ?? null);
  const resultDisplay = truncateForDisplay(resultText);
  const argsDisplay = truncateForDisplay(prettyJson(run?.args ?? args));
  const saved = onOpenReview ? savedSuggestionFromRun(run) : null;
  const tailored = onOpenTailored ? savedTailoredFromRun(run) : null;

  const tone = isError && !needsConfirmation ? 'border-bad/40 bg-bad-soft/40' : needsConfirmation ? 'border-warn/40 bg-warn-soft/50' : 'border-border bg-raised/60';

  return (
    <div data-tool-call-id={run?.toolCallId} className={`rounded-lg border text-sm transition-shadow ${tone} ${highlighted ? 'ring-2 ring-accent/70' : ''}`}>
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
      {saved || tailored ? (
        <div className="flex justify-end px-3 pb-2">
          {tailored ? (
            <button
              type="button"
              onClick={() => onOpenTailored?.(tailored.resumeId)}
              className="inline-flex items-center gap-1 rounded-md border border-border bg-panel px-2 py-1 text-xs text-accent hover:bg-accent-soft app-no-drag"
            >
              {t('tool.openTailored')}
              <ArrowRight className="h-3 w-3" />
            </button>
          ) : null}
          {saved ? (
            <button
              type="button"
              onClick={() => onOpenReview?.(saved)}
              className={`inline-flex items-center gap-1 rounded-md border border-border bg-panel px-2 py-1 text-xs text-accent hover:bg-accent-soft app-no-drag ${tailored ? 'ml-1.5' : ''}`}
            >
              {t('tool.openReview')}
              <ArrowRight className="h-3 w-3" />
            </button>
          ) : null}
        </div>
      ) : null}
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
