import { describe, expect, it } from 'vitest';
import en from '../../i18n/locales/en.json';
import zhCN from '../../i18n/locales/zh-CN.json';
import { AUDIT_ACTIONS, AUDIT_GROUPS, actionGroup, actionLabelKey, detailEntries, detailSummary, groupLabelKey, resultFilterParam, resultTone, targetText } from './auditView';

type Tree = string | { [key: string]: Tree };

function lookup(tree: Tree, path: string[]): string | null {
  let node: Tree | undefined = tree;
  for (const segment of path) {
    if (typeof node !== 'object' || node === null) return null;
    node = node[segment];
  }
  return typeof node === 'string' ? node : null;
}

describe('audit action vocabulary', () => {
  it('is unique and grouped by the first segment', () => {
    expect(new Set(AUDIT_ACTIONS).size).toBe(AUDIT_ACTIONS.length);
    expect(actionGroup('interview.create')).toBe('interview');
    expect(actionGroup('platform.write')).toBe('platform');
    expect(actionGroup('plain')).toBe('plain');
    expect(AUDIT_GROUPS[0]).toBe('app');
    expect(new Set(AUDIT_GROUPS).size).toBe(AUDIT_GROUPS.length);
    for (const group of AUDIT_GROUPS) expect(AUDIT_ACTIONS.some((action) => actionGroup(action) === group), group).toBe(true);
  });

  it('labels every known action and group in both locales, and falls back to the raw name otherwise', () => {
    for (const action of AUDIT_ACTIONS) {
      const key = actionLabelKey(action);
      expect(key, action).toBe(`audit.action.${action.replaceAll('.', '_')}`);
      expect(lookup(zhCN as Tree, ['audit', 'action', action.replaceAll('.', '_')]), action).toBeTruthy();
      expect(lookup(en as Tree, ['audit', 'action', action.replaceAll('.', '_')]), action).toBeTruthy();
    }
    for (const group of AUDIT_GROUPS) {
      expect(groupLabelKey(group), group).toBe(`audit.group.${group}`);
      expect(lookup(zhCN as Tree, ['audit', 'group', group]), group).toBeTruthy();
      expect(lookup(en as Tree, ['audit', 'group', group]), group).toBeTruthy();
    }
    expect(actionLabelKey('future.action')).toBeNull();
    expect(groupLabelKey('future')).toBeNull();
  });
});

describe('audit row presentation', () => {
  it('tones results and shows the target or a dash', () => {
    expect(resultTone('ok')).toBe('ok');
    expect(resultTone('error')).toBe('bad');
    expect(resultTone('weird')).toBe('muted');
    expect(resultTone(null)).toBe('muted');
    expect(targetText({ target: 'ticket-9' })).toBe('ticket-9');
    expect(targetText({ target: '  ' })).toBe('-');
    expect(targetText({ target: null })).toBe('-');
  });

  it('flattens detail into sorted key=value entries and a short summary', () => {
    const detail = { zed: 1, alpha: 'x', nested: { a: [1, 2] }, none: null, flag: true };
    expect(detailEntries(detail)).toEqual([
      ['alpha', 'x'],
      ['flag', 'true'],
      ['nested', '{"a":[1,2]}'],
      ['none', 'null'],
      ['zed', '1'],
    ]);
    expect(detailEntries(null)).toEqual([]);
    expect(detailSummary(detail)).toBe('alpha=x · flag=true · nested={"a":[1,2]} · …');
    expect(detailSummary(detail, 10)).toBe('alpha=x · flag=true · nested={"a":[1,2]} · none=null · zed=1');
    expect(detailSummary({ a: 1 })).toBe('a=1');
    expect(detailSummary(null)).toBeNull();
    expect(detailSummary({})).toBeNull();
  });

  it('maps the result filter to the REST parameter', () => {
    expect(resultFilterParam('all')).toBeUndefined();
    expect(resultFilterParam('ok')).toBe('ok');
    expect(resultFilterParam('error')).toBe('error');
  });
});
