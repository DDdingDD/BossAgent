// 消息列表：用户气泡 / 助手 Markdown（thinking 折叠、工具卡片）；流式中的助手消息带光标。

import { useEffect, useRef } from 'react';
import { useTranslation } from 'react-i18next';
import { User, Bot } from 'lucide-react';
import type { ContentBlock, PiMessage } from '../types';
import type { ToolRun } from '../hooks/useAgentStream';
import { MarkdownView } from './MarkdownView';
import { ToolCard } from './ToolCard';
import { messageText } from '../util';

interface MessageListProps {
  messages: PiMessage[];
  pendingMessage: PiMessage | null;
  toolRuns: Record<string, ToolRun>;
  emptyText: string;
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

function AssistantContent({ message, toolRuns, streaming }: { message: PiMessage; toolRuns: Record<string, ToolRun>; streaming: boolean }) {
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
            return <ToolCard key={index} run={toolRuns[call.id]} name={call.name} args={call.arguments} />;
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

export function MessageList({ messages, pendingMessage, toolRuns, emptyText }: MessageListProps) {
  const { t } = useTranslation();
  const containerRef = useRef<HTMLDivElement>(null);
  const stickToBottomRef = useRef(true);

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
  }, [messages, pendingMessage]);

  const visible = messages.filter((m) => m.role === 'user' || m.role === 'assistant');

  return (
    <div ref={containerRef} className="h-full overflow-y-auto px-6 py-4">
      <div className="mx-auto flex max-w-3xl flex-col gap-4">
        {visible.length === 0 && !pendingMessage ? <div className="py-16 text-center text-sm text-ink-3">{emptyText}</div> : null}
        {visible.map((message, index) =>
          isSystemMessage(message) ? (
            <div key={index} className="self-center rounded-full bg-raised px-3 py-1 text-xs text-ink-3">
              {messageText(message.content)}
            </div>
          ) : message.role === 'user' ? (
            <div key={index} className="flex items-start justify-end gap-2">
              <div className="max-w-[78%] whitespace-pre-wrap rounded-2xl rounded-tr-sm bg-accent px-4 py-2.5 text-sm text-white">{messageText(message.content)}</div>
              <div className="mt-1 flex h-7 w-7 shrink-0 items-center justify-center rounded-full bg-raised text-ink-2" title={t('message.you')}>
                <User className="h-4 w-4" />
              </div>
            </div>
          ) : (
            <div key={index} className="flex items-start gap-2">
              <div className="mt-1 flex h-7 w-7 shrink-0 items-center justify-center rounded-full bg-accent-soft text-accent" title={t('message.assistant')}>
                <Bot className="h-4 w-4" />
              </div>
              <div className="min-w-0 flex-1 rounded-2xl rounded-tl-sm border border-border/70 bg-panel px-4 py-3">
                <AssistantContent message={message} toolRuns={toolRuns} streaming={false} />
              </div>
            </div>
          ),
        )}
        {pendingMessage ? (
          <div className="flex items-start gap-2">
            <div className="mt-1 flex h-7 w-7 shrink-0 items-center justify-center rounded-full bg-accent-soft text-accent">
              <Bot className="h-4 w-4" />
            </div>
            <div className="min-w-0 flex-1 rounded-2xl rounded-tl-sm border border-border/70 bg-panel px-4 py-3">
              <AssistantContent message={pendingMessage} toolRuns={toolRuns} streaming />
            </div>
          </div>
        ) : null}
      </div>
    </div>
  );
}
