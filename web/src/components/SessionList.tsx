// 侧栏会话列表（F-04-05）：新建 / 切换 / 重命名 / 删除；Pi 就绪或会话变化时刷新索引。

import { useCallback, useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Check, Pencil, Plus, Trash2, X } from 'lucide-react';
import { api, errorMessage } from '../api';
import type { AgentSessionItem } from '../types';
import { summarize } from '../util';

interface SessionListProps {
  projectId: number | null;
  /** 当前 Pi 会话 id 与消息数变化时刷新（自动命名后标题更新）。 */
  sessionKey: string | null;
  messageCount: number;
  ready: boolean;
  onError: (message: string) => void;
}

export function SessionList({ projectId, sessionKey, messageCount, ready, onError }: SessionListProps) {
  const { t } = useTranslation();
  const [items, setItems] = useState<AgentSessionItem[]>([]);
  const [editing, setEditing] = useState<number | null>(null);
  const [draft, setDraft] = useState('');
  const [confirming, setConfirming] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);

  const reload = useCallback(async () => {
    if (!projectId) {
      setItems([]);
      return;
    }
    try {
      setItems(await api.sessions.list());
    } catch {
      // Pi 未运行时索引仍可读；其他错误静默（下次刷新）
    }
  }, [projectId]);

  useEffect(() => {
    void reload();
  }, [reload, sessionKey, messageCount]);

  const guard = async (operation: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await operation();
      await reload();
    } catch (e) {
      onError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  const startRename = (item: AgentSessionItem) => {
    setEditing(item.id);
    setDraft(item.title ?? '');
  };

  if (!projectId) return null;

  return (
    <section className="flex min-h-0 flex-1 flex-col">
      <div className="flex items-center justify-between px-3 pt-3 pb-1">
        <span className="text-xs font-semibold tracking-wide text-ink-3 uppercase">{t('session.title')}</span>
        <button
          type="button"
          disabled={!ready || busy}
          onClick={() => void guard(() => api.sessions.create())}
          className="rounded p-1 text-ink-3 hover:bg-hover hover:text-ink disabled:opacity-40"
          title={t('session.new')}
        >
          <Plus className="h-4 w-4" />
        </button>
      </div>
      <ul className="min-h-0 flex-1 overflow-y-auto px-2 pb-2">
        {items.length === 0 ? <li className="px-2 py-1 text-xs text-ink-3">{t('common.none')}</li> : null}
        {items.map((item) => {
          const active = item.pi_session_id === sessionKey;
          return (
            <li key={item.id} className={`group mb-0.5 rounded-md ${active ? 'bg-accent-soft' : 'hover:bg-hover'}`}>
              {editing === item.id ? (
                <div className="flex items-center gap-1 px-2 py-1">
                  <input
                    autoFocus
                    value={draft}
                    onChange={(event) => setDraft(event.target.value)}
                    onKeyDown={(event) => {
                      if (event.key === 'Enter') {
                        void guard(() => api.sessions.rename(item.id, draft)).then(() => setEditing(null));
                      } else if (event.key === 'Escape') {
                        setEditing(null);
                      }
                    }}
                    placeholder={t('session.newTitle')}
                    className="min-w-0 flex-1 rounded border border-border bg-panel px-2 py-0.5 text-sm text-ink"
                  />
                  <button type="button" onClick={() => void guard(() => api.sessions.rename(item.id, draft)).then(() => setEditing(null))} className="p-1 text-ok" title={t('common.save')}>
                    <Check className="h-3.5 w-3.5" />
                  </button>
                  <button type="button" onClick={() => setEditing(null)} className="p-1 text-ink-3" title={t('common.cancel')}>
                    <X className="h-3.5 w-3.5" />
                  </button>
                </div>
              ) : (
                <div className="flex items-center gap-1 pr-1">
                  <button
                    type="button"
                    disabled={!ready || active || busy}
                    onClick={() => void guard(() => api.sessions.switch(item.id))}
                    className={`min-w-0 flex-1 truncate px-2 py-1.5 text-left text-sm ${active ? 'text-accent' : 'text-ink-2'} disabled:cursor-default`}
                    title={item.title ?? undefined}
                  >
                    {summarize(item.title ?? t('session.untitled'), 28)}
                  </button>
                  {confirming === item.id ? (
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => void guard(() => api.sessions.remove(item.id)).then(() => setConfirming(null))}
                      className="rounded px-1.5 py-0.5 text-xs text-bad hover:bg-bad-soft"
                    >
                      {t('session.deleteConfirm')}
                    </button>
                  ) : (
                    <span className="hidden shrink-0 items-center group-hover:flex">
                      <button type="button" onClick={() => startRename(item)} className="p-1 text-ink-3 hover:text-ink" title={t('session.rename')}>
                        <Pencil className="h-3.5 w-3.5" />
                      </button>
                      {!active ? (
                        <button type="button" onClick={() => setConfirming(item.id)} className="p-1 text-ink-3 hover:text-bad" title={t('session.delete')}>
                          <Trash2 className="h-3.5 w-3.5" />
                        </button>
                      ) : null}
                    </span>
                  )}
                </div>
              )}
            </li>
          );
        })}
      </ul>
    </section>
  );
}
