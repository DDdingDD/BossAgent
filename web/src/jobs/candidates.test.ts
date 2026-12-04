import { describe, expect, it } from 'vitest';
import { CANDIDATE_STATUSES, INITIAL_STATUSES, canTransition, isTerminal, normalizeNote, reachable, statusLabelKey } from './candidates';

describe('reachable', () => {
  it('mirrors the Rust transition table', () => {
    expect(reachable('new')).toEqual(['triaging']);
    expect(reachable('triaging')).toEqual(['shortlisted', 'skipped']);
    expect(reachable('shortlisted')).toEqual(['applied', 'closed']);
    expect(reachable('applied')).toEqual(['interviewing']);
    expect(reachable('interviewing')).toEqual(['closed']);
  });

  it('treats closed, skipped and unknown statuses as terminal', () => {
    expect(isTerminal('closed')).toBe(true);
    expect(isTerminal('skipped')).toBe(true);
    expect(isTerminal('archived')).toBe(true);
    expect(reachable('closed')).toEqual([]);
  });

  it('offers only non-terminal statuses when adding a candidate', () => {
    expect(INITIAL_STATUSES).toEqual(['new', 'triaging', 'shortlisted', 'applied', 'interviewing']);
    expect(INITIAL_STATUSES.every((status) => CANDIDATE_STATUSES.includes(status))).toBe(true);
  });
});

describe('canTransition', () => {
  it('follows the chain and rejects shortcuts', () => {
    expect(canTransition('new', 'triaging')).toBe(true);
    expect(canTransition('new', 'applied')).toBe(false);
    expect(canTransition('triaging', 'shortlisted')).toBe(true);
    expect(canTransition('triaging', 'skipped')).toBe(true);
    expect(canTransition('shortlisted', 'applied')).toBe(true);
    expect(canTransition('shortlisted', 'interviewing')).toBe(false);
    expect(canTransition('interviewing', 'closed')).toBe(true);
  });

  it('allows keeping the status (note-only update) and nothing from a terminal state', () => {
    expect(canTransition('applied', 'applied')).toBe(true);
    expect(canTransition('closed', 'closed')).toBe(true);
    expect(canTransition('closed', 'triaging')).toBe(false);
    expect(canTransition('skipped', 'new')).toBe(false);
  });

  it('validates new candidates and unknown values', () => {
    expect(canTransition(null, 'new')).toBe(true);
    expect(canTransition(null, 'closed')).toBe(false);
    expect(canTransition(null, 'skipped')).toBe(false);
    expect(canTransition('new', 'promoted')).toBe(false);
    expect(canTransition(null, '')).toBe(false);
  });
});

describe('statusLabelKey', () => {
  it('maps every status to a translation key', () => {
    for (const status of CANDIDATE_STATUSES) expect(statusLabelKey(status)).toBe(`jobs.candidate.status.${status}`);
  });
});

describe('normalizeNote', () => {
  it('trims and treats blank as cleared', () => {
    expect(normalizeNote('  ')).toEqual({ note: null });
    expect(normalizeNote('  约了周三  ')).toEqual({ note: '约了周三' });
  });

  it('rejects notes over the limit or containing control characters', () => {
    expect(normalizeNote('长'.repeat(500))).toEqual({ note: '长'.repeat(500) });
    expect(normalizeNote('长'.repeat(501))).toEqual({ invalid: 'too_long' });
    expect(normalizeNote('两行\n备注')).toEqual({ invalid: 'control' });
    expect(normalizeNote('tab\there')).toEqual({ invalid: 'control' });
    expect(normalizeNote(`del${String.fromCharCode(0x7f)}`)).toEqual({ invalid: 'control' });
    expect(normalizeNote('中文 · ok')).toEqual({ note: '中文 · ok' });
  });
});
