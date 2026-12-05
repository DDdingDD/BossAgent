// 语言包一致性：zh-CN 与 en 的键集合相同、每个键的插值占位符相同；键名避开 i18next 的两个陷阱 ——
// 键名不能含 `.`（键分隔符），也不能叫 `count`（复数专用，会按 `_one` / `_other` 查找）。

import { describe, expect, it } from 'vitest';
import en from './locales/en.json';
import zhCN from './locales/zh-CN.json';

type Tree = string | { [key: string]: Tree };

/** 扁平化为 `a.b.c` → 文案（叶子）。 */
function flatten(tree: Tree, prefix = ''): Record<string, string> {
  if (typeof tree === 'string') return { [prefix]: tree };
  return Object.fromEntries(Object.entries(tree).flatMap(([key, value]) => Object.entries(flatten(value, prefix ? `${prefix}.${key}` : key))));
}

/** 文案里的插值占位符（排序后比较，重复出现算多次）。 */
function placeholders(text: string): string[] {
  return [...text.matchAll(/{{\s*([^{}]+?)\s*}}/g)].map((match) => match[1].trim()).sort();
}

function invalidKeys(tree: Tree, path: string[] = []): string[] {
  if (typeof tree === 'string') return [];
  return Object.entries(tree).flatMap(([key, value]) => {
    const problems = key.includes('.') || key === 'count' ? [`${[...path, key].join('.')}`] : [];
    return [...problems, ...invalidKeys(value, [...path, key])];
  });
}

const zh = flatten(zhCN as Tree);
const english = flatten(en as Tree);

describe('locales', () => {
  it('zh-CN and en expose exactly the same keys', () => {
    expect(Object.keys(english).sort()).toEqual(Object.keys(zh).sort());
  });

  it('every key interpolates the same placeholders in both locales', () => {
    for (const key of Object.keys(zh)) expect(placeholders(english[key] ?? ''), key).toEqual(placeholders(zh[key]));
  });

  it('uses no "." in key names and no key named "count"', () => {
    expect(invalidKeys(zhCN as Tree)).toEqual([]);
    expect(invalidKeys(en as Tree)).toEqual([]);
  });

  it('never ships an empty or whitespace-only message', () => {
    for (const key of Object.keys(zh)) {
      expect(zh[key].trim(), key).not.toBe('');
      expect(english[key].trim(), key).not.toBe('');
    }
  });
});
