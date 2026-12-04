// 简历上传的前置校验（PRD F-03-01）：与服务端同一规则——扩展名不区分大小写、单文件 ≤ 10,485,760 字节。
// 只做前置提示，最终以服务端校验为准；返回 i18n 错误键，通过时返回 null。

export const RESUME_EXTENSIONS = ['md', 'txt', 'pdf', 'docx'] as const;
export const MAX_RESUME_BYTES = 10 * 1024 * 1024;

export type UploadErrorKey =
  | 'resume.upload.unsupported'
  | 'resume.upload.tooLarge'
  | 'resume.upload.parseEncrypted'
  | 'resume.upload.parseCorrupt';

export function validateResumeFile(file: { name: string; size: number }): UploadErrorKey | null {
  const dot = file.name.lastIndexOf('.');
  const ext = dot >= 0 ? file.name.slice(dot + 1).toLowerCase() : '';
  if (!(RESUME_EXTENSIONS as readonly string[]).includes(ext)) return 'resume.upload.unsupported';
  if (file.size > MAX_RESUME_BYTES) return 'resume.upload.tooLarge';
  return null;
}

/** 服务端上传错误 → i18n 键（ARCH §9.2：`VALIDATION{field:"file", reason}` / `PARSE_FAILED{reason}`）；其余返回 null，界面直接显示 message。 */
export function uploadErrorKey(error: { code: string; details: unknown }): UploadErrorKey | null {
  const details = typeof error.details === 'object' && error.details !== null ? (error.details as Record<string, unknown>) : {};
  const reason = typeof details.reason === 'string' ? details.reason : '';
  if (error.code === 'PARSE_FAILED') {
    if (reason === 'encrypted') return 'resume.upload.parseEncrypted';
    if (reason === 'corrupt') return 'resume.upload.parseCorrupt';
    return null;
  }
  if (error.code === 'VALIDATION' && details.field === 'file') {
    if (reason === 'too_large') return 'resume.upload.tooLarge';
    if (reason === 'unsupported_format') return 'resume.upload.unsupported';
  }
  return null;
}
