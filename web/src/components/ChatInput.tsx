// 聊天输入框：Enter 发送 / Shift+Enter 换行；流式中变为"停止"；输入 `/` 时弹出斜杠命令（F-04-06）。
// 外部草稿（岗位页「分析新增」等入口）只预填到输入框并聚焦，由用户确认后再发送。

import { useEffect, useMemo, useRef, useState } from 'react';
import type { KeyboardEvent } from 'react';
import { useTranslation } from 'react-i18next';
import { Send, Square } from 'lucide-react';

export interface SlashCommand {
  name: string;
  description: string;
}

interface ChatInputProps {
  disabled: boolean;
  placeholder: string;
  streaming: boolean;
  commands: SlashCommand[];
  /** 其他页面预填的消息；填入后经 onDraftConsumed 清除。 */
  draft: string | null;
  onDraftConsumed: () => void;
  onSend: (text: string) => void;
  onStop: () => void;
}

export function ChatInput({ disabled, placeholder, streaming, commands, draft, onDraftConsumed, onSend, onStop }: ChatInputProps) {
  const { t } = useTranslation();
  const [value, setValue] = useState('');
  const [cursor, setCursor] = useState(0);
  const textareaRef = useRef<HTMLTextAreaElement>(null);

  // 外部草稿只消费一次：填入并聚焦，不覆盖用户已经开始输入的内容之外的状态
  useEffect(() => {
    if (draft === null) return;
    setValue(draft);
    onDraftConsumed();
    textareaRef.current?.focus();
  }, [draft, onDraftConsumed]);

  // 输入 `/xxx`（尚未输入空格）时匹配命令
  const matches = useMemo(() => {
    const match = /^\/([^\s/]*)$/.exec(value);
    if (!match || commands.length === 0) return [];
    const query = match[1].toLowerCase();
    return commands.filter((c) => c.name.toLowerCase().includes(query)).slice(0, 8);
  }, [value, commands]);

  useEffect(() => setCursor(0), [matches.length, value]);

  // textarea 随内容增高（最多 ~6 行）
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(el.scrollHeight, 160)}px`;
  }, [value]);

  const submit = () => {
    const text = value.trim();
    if (!text || disabled) return;
    onSend(text);
    setValue('');
  };

  const onKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (matches.length > 0) {
      if (event.key === 'ArrowDown') {
        event.preventDefault();
        setCursor((c) => (c + 1) % matches.length);
        return;
      }
      if (event.key === 'ArrowUp') {
        event.preventDefault();
        setCursor((c) => (c - 1 + matches.length) % matches.length);
        return;
      }
      if (event.key === 'Tab' || event.key === 'Enter') {
        event.preventDefault();
        setValue(`/${matches[cursor].name} `);
        return;
      }
      if (event.key === 'Escape') {
        setValue(`/${value.slice(1)} `);
        return;
      }
    }
    if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing) {
      event.preventDefault();
      submit();
    }
  };

  return (
    <div className="relative">
      {matches.length > 0 ? (
        <div className="absolute bottom-full left-0 mb-2 w-80 overflow-hidden rounded-lg border border-border bg-panel shadow-lg">
          <div className="border-b border-border px-3 py-1.5 text-xs text-ink-3">{t('chat.commands')}</div>
          {matches.map((command, index) => (
            <button
              key={command.name}
              type="button"
              onMouseEnter={() => setCursor(index)}
              onClick={() => setValue(`/${command.name} `)}
              className={`flex w-full flex-col items-start px-3 py-1.5 text-left ${index === cursor ? 'bg-hover' : ''}`}
            >
              <span className="font-mono text-sm text-ink">/{command.name}</span>
              <span className="text-xs text-ink-3">{command.description}</span>
            </button>
          ))}
        </div>
      ) : null}
      <div className="flex items-end gap-2 rounded-xl border border-border bg-panel p-2">
        <textarea
          ref={textareaRef}
          value={value}
          disabled={disabled}
          placeholder={placeholder}
          rows={1}
          onChange={(event) => setValue(event.target.value)}
          onKeyDown={onKeyDown}
          className="max-h-40 min-h-[36px] flex-1 resize-none bg-transparent px-2 py-1.5 text-sm text-ink placeholder:text-ink-3 focus:outline-none disabled:cursor-not-allowed"
        />
        {streaming ? (
          <button
            type="button"
            onClick={onStop}
            className="inline-flex h-9 items-center gap-1.5 rounded-lg border border-border px-3 text-sm font-medium text-ink-2 hover:bg-hover"
            title={t('chat.stop')}
          >
            <Square className="h-3.5 w-3.5" />
            {t('chat.stop')}
          </button>
        ) : (
          <button
            type="button"
            onClick={submit}
            disabled={disabled || !value.trim()}
            className="inline-flex h-9 items-center gap-1.5 rounded-lg bg-accent px-3 text-sm font-medium text-white hover:bg-accent-hover disabled:cursor-not-allowed disabled:opacity-50"
            title={t('chat.send')}
          >
            <Send className="h-3.5 w-3.5" />
            {t('chat.send')}
          </button>
        )}
      </div>
    </div>
  );
}
