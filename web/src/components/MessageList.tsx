// 消息列表：用户气泡 / 助手 Markdown（thinking 折叠、工具卡片）；流式中的助手消息带光标。
// 助手正文里的档案项引用 `[P-n]` 由 MarkdownView 改写成应用内链接，这里在容器上委托点击 → onProfileRef（切到档案页定位）。
// 用户消息末尾的固定岗位引用行（F-04-08，chat/pinned.ts）拆出来显示为气泡下方的小标签。
// `focusToolCallId`（档案卡片「查看来源消息」）：滚动到对应的工具卡片并高亮几秒，然后回调 onFocusHandled 清掉定位状态。
// 自动重试（M6，chat/retryFolding.ts）：列表渲染的是折叠后的 `items`——重试后成功的回复带一行「已自动重试 N 次」，
// 仍未成功的只留最后一条错误；`retry` 非空时末尾显示重试进度。

import { useEffect, useRef, useState } from 'react';
import type { MouseEvent } from 'react';
import { useTranslation } from 'react-i18next';
import { Pin, User, Bot, RefreshCw } from 'lucide-react';
import { profileRefFromHref } from '../agent/profileRefs';
import { splitTrailingPinned } from '../chat/pinned';
import type { FoldedMessage } from '../chat/retryFolding';
import type { SavedSuggestion } from '../resumes/suggestions';
import type { ContentBlock, PiMessage } from '../types';
import type { AutoRetry, ToolRun } from '../hooks/useAgentStream';
import { MarkdownView } from './MarkdownView';
import { ToolCard } from './ToolCard';
import { messageText } from '../util';

/** 定位高亮的持续时间。 */
const FOCUS_HIGHLIGHT_MS = 3000;

interface MessageListProps {
  /** 渲染时折叠过自动重试的消息（`foldRetries(messages)`）。 */
  items: FoldedMessage[];
  /** Pi 自动重试进行中：列表末尾显示一行进度（出错的助手消息保持原样）。 */
  retry: AutoRetry | null;
  pendingMessage: PiMessage | null;
  toolRuns: Record<string, ToolRun>;
  emptyText: string;
  /** 点击助手消息里的 `[P-n]` 引用（档案项 id）。 */
  onProfileRef?: (id: number) => void;
  /** 工具卡片「去审阅」。 */
  onOpenReview?: (target: SavedSuggestion) => void;
  /** 工具卡片「打开定制简历」。 */
  onOpenTailored?: (resumeId: number) => void;
  /** 要滚动并高亮的工具卡片（`toolCallId`）；null = 无定位。 */
  focusToolCallId?: string | null;
  /** 定位完成（或放弃）后清掉 `focusToolCallId`。 */
  onFocusHandled?: () => void;
}

function isSystemMessage(message: PiMessage): boolean {
  return message.role === 'user' && messageText(message.content).trimStart().startsWith('[BossAgent]');
}

function ThinkingBlock({ text }: { text: string }) {
  const { t } = useTranslation();
  return (
    <details className="rounded-md border border-border/70 bg-raised/50 text-sm">
      <summary className="cursor-pointer select-none px-3 py-1.5 text-xs text-ink-3">{t('message.thinking')}</summary>
      <pre className="whitespace-pre-wrap px-3 pb-2 font-sans text-xs text-ink-2">{text}</pre>
    </details>
  );
}

interface AssistantContentProps {
  message: PiMessage;
  toolRuns: Record<string, ToolRun>;
  streaming: boolean;
  onOpenReview?: (target: SavedSuggestion) => void;
  onOpenTailored?: (resumeId: number) => void;
  focusToolCallId: string | null;
}

function AssistantContent({ message, toolRuns, streaming, onOpenReview, onOpenTailored, focusToolCallId }: AssistantContentProps) {
  const { t } = useTranslation();
  if (typeof message.content === 'string') {
    return <MarkdownView text={message.content} className={streaming ? 'stream-cursor' : ''} />;
  }
  const blocks = message.content as ContentBlock[];
  const textBlocks = blocks.filter((b) => b.type === 'text');
  const lastTextIndex = textBlocks.length - 1;
  let textSeen = -1;
  return (
    <div className="space-y-2">
      {blocks.map((block, index) => {
        switch (block.type) {
          case 'text': {
            textSeen += 1;
            const text = String(block.text ?? '');
            if (!text && !streaming) return null;
            const isLast = textSeen === lastTextIndex;
            return <MarkdownView key={index} text={text} className={streaming && isLast ? 'stream-cursor' : ''} />;
          }
          case 'thinking':
            return <ThinkingBlock key={index} text={String(block.thinking ?? '')} />;
          case 'toolCall': {
            const call = block as { id: string; name: string; arguments?: unknown };
            return <ToolCard key={index} run={toolRuns[call.id]} name={call.name} args={call.arguments} onOpenReview={onOpenReview} onOpenTailored={onOpenTailored} highlighted={focusToolCallId !== null && focusToolCallId === call.id} />;
          }
          default:
            return null;
        }
      })}
      {message.errorMessage ? <div className="text-sm text-bad">{message.errorMessage}</div> : null}
      {message.stopReason === 'aborted' ? <div className="text-xs text-ink-3">{t('message.aborted')}</div> : null}
    </div>
  );
}

/** 自动重试留下的痕迹：折叠到正常回复 = 重试后成功；末尾的错误条目 = 重试后仍未成功。 */
function RetryNote({ item }: { item: FoldedMessage }) {
  const { t } = useTranslation();
  const failed = item.message.stopReason === 'error';
  return (
    <div className="mb-2 flex items-center gap-1 text-xs text-ink-3" title={failed ? undefined : item.foldedError}>
      <RefreshCw className="h-3 w-3 shrink-0" />
      <span>{failed ? t('message.retryFailed', { n: item.foldedErrors }) : t('message.retried', { n: item.foldedErrors })}</span>
    </div>
  );
}

export function MessageList({ items, retry, pendingMessage, toolRuns, emptyText, onProfileRef, onOpenReview, onOpenTailored, focusToolCallId, onFocusHandled }: MessageListProps) {
  const { t } = useTranslation();
  const containerRef = useRef<HTMLDivElement>(null);
  const stickToBottomRef = useRef(true);
  /** 正在高亮的工具卡片（定位后几秒内）。 */
  const [highlightedId, setHighlightedId] = useState<string | null>(null);

  /** 委托处理应用内档案链接（MarkdownView 已阻止默认跳转；这里只负责通知）。 */
  const onContainerClick = (event: MouseEvent<HTMLDivElement>) => {
    if (!onProfileRef) return;
    const anchor = (event.target as Element).closest('a');
    if (!anchor) return;
    const id = profileRefFromHref(anchor.getAttribute('href') ?? '');
    if (id !== null) onProfileRef(id);
  };

  // 用户位于底部时自动跟随；向上翻阅时不打扰
  useEffect(() => {
    const el = containerRef.current;
    if (!el) return undefined;
    const onScroll = () => {
      stickToBottomRef.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
    };
    el.addEventListener('scroll', onScroll);
    return () => el.removeEventListener('scroll', onScroll);
  }, []);

  useEffect(() => {
    const el = containerRef.current;
    if (el && stickToBottomRef.current) el.scrollTop = el.scrollHeight;
  }, [items, pendingMessage, retry]);

  // 定位到某张工具卡片：消息 / 工具状态每次变化都重试，找到后滚动、高亮并清掉定位状态
  useEffect(() => {
    const el = containerRef.current;
    if (!el || !focusToolCallId) return;
    const card = Array.from(el.querySelectorAll<HTMLElement>('[data-tool-call-id]')).find((node) => node.dataset.toolCallId === focusToolCallId);
    if (!card) return;
    stickToBottomRef.current = false;
    card.scrollIntoView({ block: 'center' });
    setHighlightedId(focusToolCallId);
    onFocusHandled?.();
  }, [focusToolCallId, items, toolRuns, onFocusHandled]);

  // 高亮几秒后自行褪去
  useEffect(() => {
    if (!highlightedId) return undefined;
    const timer = window.setTimeout(() => setHighlightedId(null), FOCUS_HIGHLIGHT_MS);
    return () => window.clearTimeout(timer);
  }, [highlightedId]);

  const activeFocus = focusToolCallId ?? highlightedId;

  return (
    <div ref={containerRef} className="h-full overflow-y-auto px-6 py-4" onClick={onContainerClick}>
      <div className="mx-auto flex max-w-3xl flex-col gap-4">
        {items.length === 0 && !pendingMessage ? <div className="py-16 text-center text-sm text-ink-3">{emptyText}</div> : null}
        {items.map((item, index) => {
          const message = item.message;
          return isSystemMessage(message) ? (
            <div key={index} className="self-center rounded-full bg-raised px-3 py-1 text-xs text-ink-3">
              {messageText(message.content)}
            </div>
          ) : message.role === 'user' ? (
            <UserBubble key={index} text={messageText(message.content)} />
          ) : (
            <div key={index} className="flex items-start gap-2">
              <div className="mt-1 flex h-7 w-7 shrink-0 items-center justify-center rounded-full bg-accent-soft text-accent" title={t('message.assistant')}>
                <Bot className="h-4 w-4" />
              </div>
              <div className="min-w-0 flex-1 rounded-2xl rounded-tl-sm border border-border/70 bg-panel px-4 py-3">
                {item.foldedErrors > 0 ? <RetryNote item={item} /> : null}
                <AssistantContent message={message} toolRuns={toolRuns} streaming={false} onOpenReview={onOpenReview} onOpenTailored={onOpenTailored} focusToolCallId={activeFocus} />
              </div>
            </div>
          );
        })}
        {pendingMessage ? (
          <div className="flex items-start gap-2">
            <div className="mt-1 flex h-7 w-7 shrink-0 items-center justify-center rounded-full bg-accent-soft text-accent">
              <Bot className="h-4 w-4" />
            </div>
            <div className="min-w-0 flex-1 rounded-2xl rounded-tl-sm border border-border/70 bg-panel px-4 py-3">
              <AssistantContent message={pendingMessage} toolRuns={toolRuns} streaming onOpenReview={onOpenReview} onOpenTailored={onOpenTailored} focusToolCallId={activeFocus} />
            </div>
          </div>
        ) : null}
        {retry ? (
          <div className="flex items-center gap-2 self-center rounded-full border border-border bg-raised px-3 py-1.5 text-xs text-ink-2">
            <RefreshCw className="h-3 w-3 shrink-0 animate-spin text-accent" />
            <span className="shrink-0">{t('message.autoRetrying', { attempt: retry.attempt, max: retry.maxAttempts })}</span>
            <span className="max-w-xs truncate text-ink-3" title={retry.errorMessage}>
              {retry.errorMessage}
            </span>
          </div>
        ) : null}
      </div>
    </div>
  );
}

/** 用户气泡；末尾带固定岗位引用行时只显示正文，岗位显示为气泡下方的小标签（F-04-08）。 */
function UserBubble({ text }: { text: string }) {
  const { t } = useTranslation();
  const pinned = splitTrailingPinned(text);
  return (
    <div className="flex items-start justify-end gap-2">
      <div className="max-w-[78%]">
        <div className="whitespace-pre-wrap rounded-2xl rounded-tr-sm bg-accent px-4 py-2.5 text-sm text-white">{pinned ? pinned.body : text}</div>
        {pinned ? (
          <div className="mt-1 flex items-center justify-end gap-1 text-xs text-ink-3" title={t('chat.pinnedHint')}>
            <Pin className="h-3 w-3 shrink-0" />
            <span className="truncate">{t('chat.pinnedTag', { label: pinned.label })}</span>
          </div>
        ) : null}
      </div>
      <div className="mt-1 flex h-7 w-7 shrink-0 items-center justify-center rounded-full bg-raised text-ink-2" title={t('message.you')}>
        <User className="h-4 w-4" />
      </div>
    </div>
  );
}
