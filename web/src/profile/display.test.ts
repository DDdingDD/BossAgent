import { describe, expect, it } from 'vitest';
import { byteOffsetToIndex, detailLines, detailYears, parseDetailJson, quoteRange, sourceKey } from './display';

describe('detailLines', () => {
  it('joins known head keys with the date span and lists points', () => {
    expect(
      detailLines({ company: '某公司', title: '后端工程师', start: '2019-07', end: '2024-06', points: ['负责电商系统', '带 3 人团队'] }),
    ).toEqual(['某公司 · 后端工程师 · 2019-07 – 2024-06', '负责电商系统', '带 3 人团队']);
    expect(detailLines({ school: '某大学', degree: '本科', major: '计算机', start: '2015-09', end: '2019-06' })).toEqual([
      '某大学 · 本科 · 计算机 · 2015-09 – 2019-06',
    ]);
  });

  it('shows an open-ended span when only start is given', () => {
    expect(detailLines({ name: '风控系统', role: '后端', start: '2022-03', end: '至今' })).toEqual(['风控系统 · 后端 · 2022-03 – 至今']);
    expect(detailLines({ start: '2022-03' })).toEqual(['2022-03']);
  });

  it('appends unknown keys as key: value and renders text', () => {
    expect(detailLines({ text: '十年后端经验', category: '语言', level: 3, tags: ['a', 'b'] })).toEqual([
      '十年后端经验',
      'category: 语言',
      'level: 3',
      'tags: ["a","b"]',
    ]);
  });

  it('ignores empty values and non-object detail', () => {
    expect(detailLines({ company: '', title: null, points: [], years: 5 })).toEqual([]);
    expect(detailLines(null)).toEqual([]);
    expect(detailLines(undefined)).toEqual([]);
  });
});

describe('detailYears', () => {
  it('reads a non-negative number only', () => {
    expect(detailYears({ years: 5 })).toBe(5);
    expect(detailYears({ years: '5' })).toBeNull();
    expect(detailYears({ years: -1 })).toBeNull();
    expect(detailYears({})).toBeNull();
    expect(detailYears(null)).toBeNull();
  });
});

describe('parseDetailJson', () => {
  it('accepts objects and an empty input', () => {
    expect(parseDetailJson('')).toEqual({});
    expect(parseDetailJson('  {"years": 5} ')).toEqual({ years: 5 });
  });
  it('rejects non-objects and invalid JSON', () => {
    expect(parseDetailJson('[1]')).toBeNull();
    expect(parseDetailJson('null')).toBeNull();
    expect(parseDetailJson('"x"')).toBeNull();
    expect(parseDetailJson('{years: }')).toBeNull();
  });
});

describe('byteOffsetToIndex and quoteRange', () => {
  // 与 Rust 的 locate_quote 夹具同构：偏移是原文的 UTF-8 字节数，汉字 3 字节
  const text = '姓名\n熟悉 Rust 与\nTokio';
  const quote = '熟悉 Rust 与\nTokio';

  it('converts byte offsets into JS indices', () => {
    const start = new TextEncoder().encode('姓名\n').length;
    const end = start + new TextEncoder().encode(quote).length;
    const range = quoteRange({ resume_id: 7, version: 2, start, end }, text);
    expect(range).toEqual({ start: 3, end: 18 });
    expect(text.slice(range?.start ?? -1, range?.end ?? -1)).toBe(quote);
  });

  it('handles surrogate pairs and out-of-range offsets', () => {
    expect(byteOffsetToIndex('🙂x', 4)).toBe(2);
    expect(byteOffsetToIndex('🙂x', 2)).toBe(2);
    expect(byteOffsetToIndex('ab', 99)).toBe(2);
    expect(byteOffsetToIndex('', 0)).toBe(0);
  });

  it('returns null for non-resume refs and malformed ranges', () => {
    expect(quoteRange({ by: 'user', at: '2026-12-05T00:00:00Z' }, text)).toBeNull();
    expect(quoteRange(null, text)).toBeNull();
    expect(quoteRange({ start: '0', end: 3 }, text)).toBeNull();
    expect(quoteRange({ start: 5, end: 5 }, text)).toBeNull();
    expect(quoteRange({ start: -1, end: 3 }, text)).toBeNull();
  });
});

describe('sourceKey', () => {
  it('maps unknown sources to manual', () => {
    expect(sourceKey({ source: 'resume' })).toBe('resume');
    expect(sourceKey({ source: 'conversation' })).toBe('conversation');
    expect(sourceKey({ source: 'manual' })).toBe('manual');
    expect(sourceKey({ source: 'something-else' })).toBe('manual');
  });
});
