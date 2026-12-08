import { describe, expect, it } from 'vitest';
import type { PiMessage } from '../types';
import { foldRetries } from './retryFolding';

const user = (text: string): PiMessage => ({ role: 'user', content: text });
const assistant = (text: string): PiMessage => ({ role: 'assistant', content: text, stopReason: 'stop' });
const failed = (errorMessage: string, text = ''): PiMessage => ({ role: 'assistant', content: text, stopReason: 'error', errorMessage });
const toolResult = (): PiMessage => ({ role: 'toolResult', content: 'ok', toolCallId: 'c1' });

describe('foldRetries', () => {
  it('folds consecutive failed attempts into the reply that eventually succeeded', () => {
    const items = foldRetries([user('你好'), failed('fetch failed'), failed('fetch failed'), failed('timeout'), assistant('你好！')]);
    expect(items.map((item) => item.message.content)).toEqual(['你好', '你好！']);
    expect(items[1].foldedErrors).toBe(3);
    // 被折叠的错误原文取最后一条
    expect(items[1].foldedError).toBe('timeout');
    expect(items[0].foldedErrors).toBe(0);
  });

  it('keeps only the last failed attempt when the run ends the list', () => {
    const items = foldRetries([user('你好'), failed('fetch failed'), failed('fetch failed'), failed('timeout')]);
    expect(items).toHaveLength(2);
    expect(items[1].message.stopReason).toBe('error');
    expect(items[1].message.errorMessage).toBe('timeout');
    expect(items[1].foldedErrors).toBe(2);
    expect(items[1].foldedError).toBe('');
  });

  it('keeps only the last failed attempt before a user message', () => {
    const items = foldRetries([failed('a'), failed('b'), user('再试试'), assistant('好')]);
    expect(items.map((item) => item.message.role)).toEqual(['assistant', 'user', 'assistant']);
    expect(items[0].message.errorMessage).toBe('b');
    expect(items[0].foldedErrors).toBe(1);
    expect(items[2].foldedErrors).toBe(0);
  });

  it('handles every combination independently', () => {
    const items = foldRetries([failed('a'), assistant('1'), failed('b'), failed('c'), assistant('2'), failed('d'), failed('e')]);
    expect(items.map((item) => item.foldedErrors)).toEqual([1, 2, 1]);
    expect(items.map((item) => item.message.stopReason)).toEqual(['stop', 'stop', 'error']);
  });

  it('leaves a single failure and untouched conversations alone', () => {
    expect(foldRetries([user('hi'), failed('boom'), user('again'), assistant('ok')]).map((item) => item.foldedErrors)).toEqual([0, 0, 0, 0]);
    expect(foldRetries([])).toEqual([]);
  });

  it('keeps the last error when the user aborted instead of folding it into the aborted message', () => {
    const aborted: PiMessage = { role: 'assistant', content: '残文', stopReason: 'aborted' };
    const items = foldRetries([failed('a'), failed('b'), aborted, user('再来')]);
    expect(items.map((item) => item.message.content)).toEqual(['', '残文', '再来']);
    expect(items[0].message.errorMessage).toBe('b');
    expect(items.map((item) => item.foldedErrors)).toEqual([1, 0, 0]);
  });

  it('drops other roles and keeps the visible order', () => {
    const items = foldRetries([user('hi'), assistant(''), toolResult(), failed('a'), assistant('done')]);
    expect(items.map((item) => item.message.role)).toEqual(['user', 'assistant', 'assistant']);
    expect(items[2].foldedErrors).toBe(1);
  });
});
