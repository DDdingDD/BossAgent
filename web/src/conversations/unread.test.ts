import { describe, expect, it } from 'vitest';
import type { ToolRun } from '../hooks/useAgentStream';
import type { ConversationUnread } from '../types';
import { applyUnreadSnapshot, clearUnread, conversationRunsKey, unreadCount } from './unread';

const item = (jobId: number, unreadCount: number): ConversationUnread => ({ job_id: jobId, unread_count: unreadCount, last_message_at: null });

describe('applyUnreadSnapshot', () => {
  it('replaces the map with the jobs that have unread messages', () => {
    expect(applyUnreadSnapshot([item(3, 2), item(7, 1)])).toEqual({ 3: 2, 7: 1 });
  });

  it('drops zero counts and yields an empty map for an empty snapshot', () => {
    expect(applyUnreadSnapshot([item(3, 0)])).toEqual({});
    expect(applyUnreadSnapshot([])).toEqual({});
  });
});

describe('clearUnread', () => {
  it('removes only the job that was read and keeps the others', () => {
    const map = applyUnreadSnapshot([item(3, 2), item(7, 1)]);
    expect(clearUnread(map, 3)).toEqual({ 7: 1 });
    // 不改原对象：React 状态靠引用变化触发重渲染
    expect(map).toEqual({ 3: 2, 7: 1 });
  });

  it('returns the same object when the job has no unread messages', () => {
    const map = applyUnreadSnapshot([item(3, 2)]);
    expect(clearUnread(map, 9)).toBe(map);
    expect(clearUnread({}, 9)).toEqual({});
  });
});

describe('unreadCount', () => {
  it('is 0 for unknown jobs and without a selected job', () => {
    const map = applyUnreadSnapshot([item(3, 2)]);
    expect(unreadCount(map, 3)).toBe(2);
    expect(unreadCount(map, 4)).toBe(0);
    expect(unreadCount(map, null)).toBe(0);
  });
});

describe('conversationRunsKey', () => {
  const run = (toolName: string, status: ToolRun['status']): ToolRun => ({ toolCallId: 'ignored', toolName, status });

  it('lists finished conversation tool runs by call id regardless of insertion order', () => {
    const a = { ...run('mcp__bossagent__get_conversation', 'done'), toolCallId: 'b' };
    const b = { ...run('mcp__bossagent__send_message', 'error'), toolCallId: 'a' };
    expect(conversationRunsKey({ b: a, a: b })).toBe('a,b');
  });

  it('ignores running calls and tools that do not touch conversations', () => {
    const runs = {
      x: run('mcp__bossagent__list_conversations', 'running'),
      y: run('mcp__bossagent__search_jobs', 'done'),
      z: run('mcp__bossagent__save_tailored_resume', 'done'),
    };
    expect(conversationRunsKey(runs)).toBe('');
    expect(conversationRunsKey({ ...runs, w: run('mcp__bossagent__exchange_wechat', 'done') })).toBe('w');
  });

  it('treats every conversation tool as relevant once it has finished', () => {
    const names = ['get_conversation', 'list_conversations', 'send_greeting', 'send_message', 'exchange_wechat'];
    expect(conversationRunsKey(Object.fromEntries(names.map((name, i) => [String(i), run(`mcp__bossagent__${name}`, 'done')])))).toBe('0,1,2,3,4');
  });
});
