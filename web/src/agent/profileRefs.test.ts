import { describe, expect, it } from 'vitest';
import { PROFILE_REF_SCHEME, isProfileRefHref, linkProfileRefs, parseProfileRef, profileRefFromHref } from './profileRefs';

describe('linkProfileRefs', () => {
  it('rewrites bare refs into app links', () => {
    expect(linkProfileRefs('已覆盖 [P-12]，缺口见 [P-3]。')).toBe(`已覆盖 [P-12](${PROFILE_REF_SCHEME}12)，缺口见 [P-3](${PROFILE_REF_SCHEME}3)。`);
    // 表格单元格里同样生效
    expect(linkProfileRefs('| a | [P-1] |')).toBe(`| a | [P-1](${PROFILE_REF_SCHEME}1) |`);
  });

  it('leaves code blocks, inline code and existing links alone', () => {
    const fence = '`'.repeat(3);
    const fenced = `${fence}\n[P-12]\n${fence}\n[P-12]`;
    expect(linkProfileRefs(fenced)).toBe(`${fence}\n[P-12]\n${fence}\n[P-12](${PROFILE_REF_SCHEME}12)`);
    expect(linkProfileRefs('`[P-12]` 与 [P-12]')).toBe('`[P-12]` 与 [P-12](bossagent:profile/12)');
    expect(linkProfileRefs('[P-12](https://example.com)')).toBe('[P-12](https://example.com)');
    expect(linkProfileRefs('[P-12][ref]')).toBe('[P-12][ref]');
    // 已改写过的文本再过一遍不会嵌套
    const once = linkProfileRefs('见 [P-7]');
    expect(linkProfileRefs(once)).toBe(once);
  });

  it('ignores things that are not refs', () => {
    expect(linkProfileRefs('[P-] [P-abc] [p-12] [P-12a] P-12')).toBe('[P-] [P-abc] [p-12] [P-12a] P-12');
  });

  it('handles tilde fences', () => {
    expect(linkProfileRefs('~~~\n[P-1]\n~~~\n[P-2]')).toBe(`~~~\n[P-1]\n~~~\n[P-2](${PROFILE_REF_SCHEME}2)`);
  });
});

describe('parseProfileRef / profileRefFromHref', () => {
  it('parses the exact ref form and the app link', () => {
    expect(parseProfileRef('[P-12]')).toBe(12);
    expect(parseProfileRef(' [P-0] ')).toBe(0);
    expect(parseProfileRef('x [P-12]')).toBeNull();
    expect(parseProfileRef('[P-1][P-2]')).toBeNull();
    expect(profileRefFromHref(`${PROFILE_REF_SCHEME}12`)).toBe(12);
    expect(profileRefFromHref(`${PROFILE_REF_SCHEME}12#top`)).toBe(12);
    expect(profileRefFromHref('https://example.com/P-12')).toBeNull();
    expect(profileRefFromHref(`${PROFILE_REF_SCHEME}`)).toBeNull();
    expect(isProfileRefHref(`${PROFILE_REF_SCHEME}3`)).toBe(true);
    expect(isProfileRefHref('https://example.com')).toBe(false);
    expect(isProfileRefHref(undefined)).toBe(false);
  });
});
