import { describe, expect, it } from 'vitest';
import { MAX_RESUME_BYTES, uploadErrorKey, validateResumeFile } from './upload';

describe('validateResumeFile', () => {
  it('accepts the four supported extensions regardless of case', () => {
    expect(validateResumeFile({ name: '简历.md', size: 10 })).toBeNull();
    expect(validateResumeFile({ name: 'resume.TXT', size: 10 })).toBeNull();
    expect(validateResumeFile({ name: 'C:\\fakepath\\示例-后端工程师.PDF', size: 10 })).toBeNull();
    expect(validateResumeFile({ name: '.docx', size: 10 })).toBeNull();
  });

  it('rejects other extensions, double extensions and missing ones', () => {
    expect(validateResumeFile({ name: 'resume.exe', size: 10 })).toBe('resume.upload.unsupported');
    expect(validateResumeFile({ name: 'resume', size: 10 })).toBe('resume.upload.unsupported');
    expect(validateResumeFile({ name: 'resume.pdf.zip', size: 10 })).toBe('resume.upload.unsupported');
    expect(validateResumeFile({ name: '', size: 10 })).toBe('resume.upload.unsupported');
  });

  it('applies the 10 MB limit after the extension check', () => {
    expect(validateResumeFile({ name: 'resume.pdf', size: MAX_RESUME_BYTES })).toBeNull();
    expect(validateResumeFile({ name: 'resume.pdf', size: MAX_RESUME_BYTES + 1 })).toBe('resume.upload.tooLarge');
    expect(validateResumeFile({ name: 'resume.exe', size: MAX_RESUME_BYTES + 1 })).toBe('resume.upload.unsupported');
  });
});

describe('uploadErrorKey', () => {
  it('maps the server error envelope to a message key', () => {
    expect(uploadErrorKey({ code: 'VALIDATION', details: { field: 'file', reason: 'unsupported_format' } })).toBe('resume.upload.unsupported');
    expect(uploadErrorKey({ code: 'VALIDATION', details: { field: 'file', reason: 'too_large' } })).toBe('resume.upload.tooLarge');
    expect(uploadErrorKey({ code: 'PARSE_FAILED', details: { reason: 'encrypted' } })).toBe('resume.upload.parseEncrypted');
    expect(uploadErrorKey({ code: 'PARSE_FAILED', details: { reason: 'corrupt' } })).toBe('resume.upload.parseCorrupt');
  });

  it('returns null for anything else so the server message is shown as is', () => {
    expect(uploadErrorKey({ code: 'VALIDATION', details: { field: 'ids', reason: 'too_large' } })).toBeNull();
    expect(uploadErrorKey({ code: 'VALIDATION', details: null })).toBeNull();
    expect(uploadErrorKey({ code: 'PARSE_FAILED', details: { reason: 'other' } })).toBeNull();
    expect(uploadErrorKey({ code: 'INTERNAL', details: { reason: 'encrypted' } })).toBeNull();
  });
});
