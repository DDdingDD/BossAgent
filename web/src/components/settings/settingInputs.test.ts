import { describe, expect, it } from 'vitest';
import {
  CHROMEDRIVER_PATH_KEY,
  NUMBER_SETTINGS,
  buildMessagingPatch,
  messagingDrafts,
  numberSetting,
  parseBoundedNumber,
} from './settingInputs';

describe('parseBoundedNumber', () => {
  it('accepts integers inside the range, including both ends', () => {
    expect(parseBoundedNumber('60', 30, 3600)).toEqual({ ok: true, value: 60 });
    expect(parseBoundedNumber(' 120 ', 30, 3600)).toEqual({ ok: true, value: 120 });
    expect(parseBoundedNumber('30', 30, 3600)).toEqual({ ok: true, value: 30 });
    expect(parseBoundedNumber('3600', 30, 3600)).toEqual({ ok: true, value: 3600 });
  });

  it('reports empty, non-integer and out-of-range input', () => {
    expect(parseBoundedNumber('', 30, 3600)).toEqual({ ok: false, problem: 'empty' });
    expect(parseBoundedNumber('   ', 30, 3600)).toEqual({ ok: false, problem: 'empty' });
    for (const text of ['abc', '1.5', '60s', 'NaN']) {
      expect(parseBoundedNumber(text, 30, 3600), text).toEqual({ ok: false, problem: 'notInteger' });
    }
    expect(parseBoundedNumber('29', 30, 3600)).toEqual({ ok: false, problem: 'outOfRange' });
    expect(parseBoundedNumber('3601', 30, 3600)).toEqual({ ok: false, problem: 'outOfRange' });
    expect(parseBoundedNumber('80', 1024, 65535)).toEqual({ ok: false, problem: 'outOfRange' });
  });
});

describe('numberSetting', () => {
  it('falls back to the documented default unless a finite number is stored', () => {
    expect(numberSetting(120, 'minIntervalS')).toBe(120);
    for (const raw of [undefined, null, '120', Number.NaN, Number.POSITIVE_INFINITY]) {
      expect(numberSetting(raw, 'minIntervalS'), String(raw)).toBe(60);
    }
    expect(numberSetting(undefined, 'dailyGreetings')).toBe(10);
    expect(numberSetting(undefined, 'cdpPort')).toBe(9333);
    expect(numberSetting(undefined, 'chromedriverPort')).toBe(9515);
  });

  it('keeps defaults and ranges in line with appendix F', () => {
    expect(NUMBER_SETTINGS).toEqual({
      minIntervalS: { key: 'throttle.min_interval_s', min: 30, max: 3600, fallback: 60 },
      dailyGreetings: { key: 'throttle.daily_greetings', min: 1, max: 50, fallback: 10 },
      cdpPort: { key: 'cdp.port', min: 1024, max: 65535, fallback: 9333 },
      chromedriverPort: { key: 'chromedriver.port', min: 1024, max: 65535, fallback: 9515 },
    });
    expect(CHROMEDRIVER_PATH_KEY).toBe('chromedriver.path');
  });
});

describe('messagingDrafts', () => {
  it('starts from defaults when nothing is stored and from the stored values otherwise', () => {
    expect(messagingDrafts(null)).toEqual({
      minIntervalS: '60',
      dailyGreetings: '10',
      cdpPort: '9333',
      chromedriverPort: '9515',
      chromedriverPath: '',
    });
    expect(
      messagingDrafts({
        'throttle.min_interval_s': 300,
        'throttle.daily_greetings': 5,
        'cdp.port': 9222,
        'chromedriver.port': 9516,
        'chromedriver.path': 'D:/driver/chromedriver.exe',
      }),
    ).toEqual({
      minIntervalS: '300',
      dailyGreetings: '5',
      cdpPort: '9222',
      chromedriverPort: '9516',
      chromedriverPath: 'D:/driver/chromedriver.exe',
    });
  });
});

describe('buildMessagingPatch', () => {
  it('produces an empty patch when the drafts match the stored values (or the defaults)', () => {
    for (const stored of [null, { 'throttle.min_interval_s': 300, 'cdp.port': 9222 }]) {
      const result = buildMessagingPatch(messagingDrafts(stored), stored);
      expect(result.patch, JSON.stringify(stored)).toEqual({});
      expect(result.problems).toEqual({});
      expect(result.dirty).toBe(false);
    }
  });

  it('only sends the keys that changed', () => {
    const stored = { 'throttle.min_interval_s': 60, 'throttle.daily_greetings': 10, 'cdp.port': 9333, 'chromedriver.port': 9515 };
    const result = buildMessagingPatch({ ...messagingDrafts(stored), minIntervalS: '120', cdpPort: ' 9222 ' }, stored);
    expect(result).toEqual({ patch: { 'throttle.min_interval_s': 120, 'cdp.port': 9222 }, problems: {}, dirty: true });
  });

  it('sends the default when a stored value is edited back to it', () => {
    const stored = { 'throttle.min_interval_s': 300 };
    const result = buildMessagingPatch({ ...messagingDrafts(stored), minIntervalS: '60' }, stored);
    expect(result.patch).toEqual({ 'throttle.min_interval_s': 60 });
    expect(result.dirty).toBe(true);
  });

  it('refuses to build a patch while any number input is invalid, but still reports the drafts as dirty', () => {
    const result = buildMessagingPatch({ ...messagingDrafts(null), minIntervalS: '10', dailyGreetings: '', chromedriverPath: 'D:/driver/chromedriver.exe' }, null);
    expect(result.patch).toEqual({});
    expect(result.problems).toEqual({ minIntervalS: 'outOfRange', dailyGreetings: 'empty' });
    expect(result.dirty).toBe(true);

    const untouched = buildMessagingPatch({ ...messagingDrafts(null), minIntervalS: '' }, null);
    expect(untouched.problems).toEqual({ minIntervalS: 'empty' });
    expect(untouched.dirty).toBe(true);
  });

  it('trims the chromedriver path and treats an absent setting as an empty path', () => {
    expect(buildMessagingPatch({ ...messagingDrafts(null), chromedriverPath: '  ' }, { 'chromedriver.path': '' }).patch).toEqual({});
    expect(buildMessagingPatch({ ...messagingDrafts(null), chromedriverPath: ' D:/driver/chromedriver.exe ' }, null).patch).toEqual({
      'chromedriver.path': 'D:/driver/chromedriver.exe',
    });
    expect(
      buildMessagingPatch({ ...messagingDrafts(null), chromedriverPath: '' }, { 'chromedriver.path': 'D:/driver/chromedriver.exe' }).patch,
    ).toEqual({ 'chromedriver.path': '' });
  });
});
