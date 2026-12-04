// 简历上传区（PRD F-03-01 / F-03-02）：拖拽或点选文件 → 前置校验（扩展名 / 10 MB）→ POST /api/resumes（multipart）。
// 成功的新版本交给父组件（刷新版本列表、提示、触发解析）；服务端拒绝（格式 / 大小 / 加密 / 损坏）按错误信封提示。

import { useRef, useState, type DragEvent } from 'react';
import { useTranslation } from 'react-i18next';
import { LoaderCircle, Upload } from 'lucide-react';
import { ApiError, api, errorMessage } from '../../api';
import { uploadErrorKey, validateResumeFile } from '../../profile/upload';
import type { ResumeView } from '../../types';

interface ResumeUploaderProps {
  projectId: number;
  disabled: boolean;
  /** 上传成功（父组件刷新版本列表、提示并触发解析）。 */
  onUploaded: (resume: ResumeView) => void;
}

export function ResumeUploader({ projectId, disabled, onUploaded }: ResumeUploaderProps) {
  const { t } = useTranslation();
  const inputRef = useRef<HTMLInputElement>(null);
  const [dragging, setDragging] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const pick = async (file: File | undefined) => {
    if (!file || busy || disabled) return;
    const invalid = validateResumeFile(file);
    if (invalid) {
      setError(t(invalid));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      onUploaded(await api.resumes.upload(file, projectId));
    } catch (e) {
      const key = e instanceof ApiError ? uploadErrorKey(e) : null;
      setError(key ? t(key) : errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  const onDrop = (event: DragEvent<HTMLDivElement>) => {
    event.preventDefault();
    setDragging(false);
    void pick(event.dataTransfer.files[0]);
  };

  return (
    <div>
      <div
        role="button"
        tabIndex={disabled || busy ? -1 : 0}
        aria-disabled={disabled || busy}
        onClick={() => {
          if (!disabled && !busy) inputRef.current?.click();
        }}
        onKeyDown={(event) => {
          if (event.key === 'Enter' || event.key === ' ') {
            event.preventDefault();
            if (!disabled && !busy) inputRef.current?.click();
          }
        }}
        onDragOver={(event) => {
          event.preventDefault();
          if (!disabled && !busy) setDragging(true);
        }}
        onDragLeave={() => setDragging(false)}
        onDrop={onDrop}
        className={`flex flex-col items-center justify-center gap-1.5 rounded-lg border border-dashed px-4 py-5 text-center transition-colors ${
          dragging ? 'border-accent bg-accent-soft' : 'border-border bg-canvas'
        } ${disabled || busy ? 'opacity-60' : 'cursor-pointer hover:bg-hover'}`}
      >
        {busy ? <LoaderCircle className="h-5 w-5 animate-spin text-ink-3" /> : <Upload className="h-5 w-5 text-ink-3" />}
        <div className="text-sm text-ink-2">{busy ? t('resume.upload.uploading') : t('resume.upload.drop')}</div>
        <div className="text-xs text-ink-3">{t('resume.upload.hint')}</div>
      </div>
      <input
        ref={inputRef}
        type="file"
        accept=".md,.txt,.pdf,.docx"
        className="hidden"
        onChange={(event) => {
          void pick(event.target.files?.[0]);
          // 同一文件再次选择也要触发 change
          event.target.value = '';
        }}
      />
      {error ? (
        <div className="mt-2 rounded-md border border-bad/40 bg-bad-soft px-3 py-2 text-xs text-bad">{error}</div>
      ) : null}
    </div>
  );
}
