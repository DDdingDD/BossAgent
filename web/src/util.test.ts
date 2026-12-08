import { describe, expect, it } from 'vitest';
import { attachmentFilename, localFileStamp } from './util';

describe('attachmentFilename', () => {
  it('takes the quoted filename from the disposition header', () => {
    expect(attachmentFilename('attachment; filename="bossagent-diagnostics-20261207-093000.zip"', 'fallback.zip')).toBe('bossagent-diagnostics-20261207-093000.zip');
  });

  it('accepts an unquoted value up to the next parameter', () => {
    expect(attachmentFilename('attachment; filename=report.zip; size=12', 'fallback.zip')).toBe('report.zip');
  });

  it('falls back when the header is missing, empty, or has no usable name', () => {
    for (const header of [null, undefined, '', 'attachment', 'attachment; filename=""', 'attachment; filename="."', "attachment; filename='..'", 'attachment; filename*=UTF-8\'\'x.zip']) {
      expect(attachmentFilename(header, 'fallback.zip'), String(header)).toBe('fallback.zip');
    }
  });

  it('strips path separators and control characters so the name cannot escape the save location', () => {
    expect(attachmentFilename('attachment; filename="..\\..\\evil.zip"', 'fallback.zip')).toBe('.._.._evil.zip');
    expect(attachmentFilename(`attachment; filename="a\nb\tc.zip"`, 'fallback.zip')).toBe('abc.zip');
  });
});

describe('localFileStamp', () => {
  it('formats local date and time as YYYYMMDD-HHMMSS with zero padding', () => {
    expect(localFileStamp(new Date(2026, 11, 7, 9, 5, 3))).toBe('20261207-090503');
    expect(localFileStamp(new Date(2026, 0, 1, 0, 0, 0))).toBe('20260101-000000');
  });

  it('defaults to now and matches the backend file-name stamp shape', () => {
    expect(localFileStamp()).toMatch(/^\d{8}-\d{6}$/);
  });
});
