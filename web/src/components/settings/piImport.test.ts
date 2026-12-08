import { describe, expect, it } from 'vitest';
import type { ImportCandidate } from '../../types';
import { applyPicks, credentialKey, defaultSelection, hasWrites, modelLabel, refusalKey, selectedCount, sourceKey, summaryParts } from './piImport';

function candidate(id: string, patch: Partial<ImportCandidate> = {}): ImportCandidate {
  return { id, builtin: false, models: [], credential: 'none', exists_here: false, importable: true, missing_env: [], ...patch };
}

const candidates: ImportCandidate[] = [
  candidate('anthropic', { builtin: true, credential: 'literal', api_key_masked: '••••wxyz', models: [{ id: 'claude-x', name: 'Claude X' }, { id: 'claude-y' }] }),
  candidate('google', { builtin: true, credential: 'oauth', importable: false, refusal: 'oauth_login' }),
  candidate('my-proxy', { base_url: 'https://proxy.example.com/v1', api: 'openai-completions', credential: 'env', api_key_masked: '••••4242' }),
  candidate('xai', { builtin: true, credential: 'env', importable: false, refusal: 'env_not_set', missing_env: ['XAI_API_KEY'] }),
  candidate('ollama', { exists_here: true, base_url: 'http://127.0.0.1:11434/v1', api: 'openai-completions' }),
  candidate('has space', { importable: false, refusal: 'invalid_id' }),
];

describe('defaultSelection', () => {
  it('pre-checks importable candidates that do not collide with configured providers', () => {
    expect(defaultSelection(candidates)).toEqual({ anthropic: true, 'my-proxy': true });
    expect(defaultSelection([])).toEqual({});
  });
});

describe('applyPicks / selectedCount', () => {
  it('follows the preview order and marks existing providers as overwrite', () => {
    const selected = { anthropic: true, google: true, 'my-proxy': false, ollama: true, 'has space': true, unknown: true };
    expect(applyPicks(candidates, selected)).toEqual([{ id: 'anthropic' }, { id: 'ollama', overwrite: true }]);
    expect(selectedCount(candidates, selected)).toBe(2);
  });

  it('never submits a refused candidate even if it is marked selected', () => {
    expect(applyPicks(candidates, { google: true, xai: true, 'has space': true })).toEqual([]);
    expect(applyPicks(candidates, {})).toEqual([]);
  });
});

describe('i18n keys', () => {
  it('maps credential, refusal and source to settings.import.* keys', () => {
    expect(credentialKey('literal')).toBe('settings.import.credential.literal');
    expect(credentialKey('command')).toBe('settings.import.credential.command');
    expect(refusalKey('oauth_login')).toBe('settings.import.refusal.oauth_login');
    expect(refusalKey(undefined)).toBeNull();
    expect(sourceKey('default')).toBe('settings.import.sourceDefault');
    expect(sourceKey('custom')).toBe('settings.import.sourceCustom');
  });
});

describe('modelLabel', () => {
  it('prefers display names and returns null without models', () => {
    expect(modelLabel(candidates[0].models)).toBe('Claude X, claude-y');
    expect(modelLabel([])).toBeNull();
  });
});

describe('summaryParts / hasWrites', () => {
  it('keeps only non-empty parts in a fixed order', () => {
    const outcome = { imported: ['openai', 'groq'], overwritten: [], skipped: ['anthropic'] };
    expect(summaryParts(outcome)).toEqual([
      { key: 'imported', ids: ['openai', 'groq'] },
      { key: 'skipped', ids: ['anthropic'] },
    ]);
    expect(summaryParts({ imported: [], overwritten: [], skipped: [] })).toEqual([]);
  });

  it('reports whether anything was written (Pi restarts only then)', () => {
    expect(hasWrites({ imported: ['a'], overwritten: [], skipped: ['b'] })).toBe(true);
    expect(hasWrites({ imported: [], overwritten: ['a'], skipped: [] })).toBe(true);
    expect(hasWrites({ imported: [], overwritten: [], skipped: ['a'] })).toBe(false);
  });
});
