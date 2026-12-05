import { describe, expect, it } from 'vitest';
import { ApiError } from '../api';
import { isPinnedRejected, jobLabel, pinnedLine, splitTrailingPinned, withPinnedLine } from './pinned';

const JOB = { id: 123, title: '后端开发', company: '字节跳动', city: '上海', salary_text: '25-40K' };

describe('pinned job line', () => {
  it('formats the reference line and appends it to the message', () => {
    expect(jobLabel(JOB)).toBe('字节跳动 · 后端开发 · 上海 · 25-40K');
    expect(jobLabel({ ...JOB, salary_text: '', city: '  ' })).toBe('字节跳动 · 后端开发');
    expect(pinnedLine(JOB)).toBe('[岗位 #123] 字节跳动 · 后端开发 · 上海 · 25-40K');
    expect(withPinnedLine('这个岗位帮我看看简历怎么调  \n', JOB)).toBe('这个岗位帮我看看简历怎么调\n\n[岗位 #123] 字节跳动 · 后端开发 · 上海 · 25-40K');
  });

  it('splits the trailing line back out for rendering', () => {
    expect(splitTrailingPinned(withPinnedLine('这个岗位帮我看看简历怎么调', JOB))).toEqual({
      id: 123,
      label: '字节跳动 · 后端开发 · 上海 · 25-40K',
      body: '这个岗位帮我看看简历怎么调',
    });
    // 多行正文保留
    expect(splitTrailingPinned(withPinnedLine('第一行\n\n第二行', JOB))?.body).toBe('第一行\n\n第二行');
    // 正文里的引用行不受影响，只看最后一行
    expect(splitTrailingPinned('[岗位 #1] 甲 · 乙\n正文')).toBeNull();
    // 只有引用行、没有正文 → 不是固定岗位消息
    expect(splitTrailingPinned('[岗位 #123] 字节跳动 · 后端开发')).toBeNull();
    expect(splitTrailingPinned('[岗位 #abc] 字节跳动 · 后端开发')).toBeNull();
    expect(splitTrailingPinned('普通消息')).toBeNull();
    expect(splitTrailingPinned('')).toBeNull();
  });

  it('recognizes the 404 that means the pinned job is outside the agent project', () => {
    expect(isPinnedRejected(new ApiError(404, 'NOT_FOUND', '岗位不存在', null))).toBe(true);
    expect(isPinnedRejected(new ApiError(409, 'TASK_RUNNING', 'x', null))).toBe(false);
    expect(isPinnedRejected(new Error('boom'))).toBe(false);
    expect(isPinnedRejected(null)).toBe(false);
  });
});
