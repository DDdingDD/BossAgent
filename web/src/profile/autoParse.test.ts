import { describe, expect, it } from 'vitest';
import { PROFILE_PROMPT, RESUME_MATCH_PROMPT, autoSendBlocker, dispositionAccepted } from './autoParse';

const ready = { projectId: 1, status: 'ready', connection: 'open' } as const;
const pending = { projectId: 1, resumeId: 7, version: 3 };

describe('autoSendBlocker', () => {
  it('allows the automatic send only when everything lines up', () => {
    expect(autoSendBlocker(pending, ready)).toBe('none');
  });

  it('reports the first unmet precondition in order', () => {
    expect(autoSendBlocker(null, ready)).toBe('no_pending');
    expect(autoSendBlocker(pending, { ...ready, projectId: 2 })).toBe('other_project');
    expect(autoSendBlocker(pending, { ...ready, projectId: null })).toBe('other_project');
    expect(autoSendBlocker(pending, { ...ready, status: 'spawning' })).toBe('not_ready');
    expect(autoSendBlocker(pending, { ...ready, status: null })).toBe('not_ready');
    expect(autoSendBlocker(pending, { ...ready, connection: 'reconnecting' })).toBe('offline');
  });
});

describe('dispositionAccepted', () => {
  it('accepts started and queued only', () => {
    expect(dispositionAccepted('started')).toBe(true);
    expect(dispositionAccepted('queued')).toBe(true);
    expect(dispositionAccepted('handled')).toBe(false);
    expect(dispositionAccepted('')).toBe(false);
    expect(dispositionAccepted('Started')).toBe(false);
  });
});

describe('prompts', () => {
  it('derives the profile prompt from the skill command', () => {
    expect(RESUME_MATCH_PROMPT).toBe('/skill:resume-match');
    expect(PROFILE_PROMPT).toBe(`${RESUME_MATCH_PROMPT} 生成求职画像`);
  });
});
