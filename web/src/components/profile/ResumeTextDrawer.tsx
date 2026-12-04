// 简历原文抽屉（PRD F-03-05 / AC-03-3）：读取 GET /api/resumes/:id/text，按档案项的 source_ref（UTF-8 字节偏移）高亮引用并滚到可见处。
// 原文只是数据：以纯文本渲染（pre-wrap），不解析任何标记；Esc 关闭（有模态框时让位）。

import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { X } from 'lucide-react';
import { api, errorMessage } from '../../api';
import { quoteRange } from '../../profile/display';
import type { ResumeText, ResumeView } from '../../types';

interface ResumeTextDrawerProps {
  resume: ResumeView;
  projectId: number;
  /** 要高亮的档案项 `source_ref`；null = 只查看原文。 */
  highlight: Record<string, unknown> | null;
  onClose: () => void;
}

export function ResumeTextDrawer({ resume, projectId, highlight, onClose }: ResumeTextDrawerProps) {
  const { t } = useTranslation();
  const [data, setData] = useState<ResumeText | null>(null);
  const [error, setError] = useState<string | null>(null);
  const callbacks = useRef({ onClose });
  callbacks.current = { onClose };
  const markRef = useRef<HTMLElement>(null);

  useEffect(() => {
    let cancelled = false;
    setData(null);
    setError(null);
    api.resumes
      .text(resume.id, projectId)
      .then((text) => {
        if (!cancelled) setData(text);
      })
      .catch((e: unknown) => {
        if (!cancelled) setError(errorMessage(e));
      });
    return () => {
      cancelled = true;
    };
  }, [resume.id, projectId]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !document.querySelector('[aria-modal="true"]')) callbacks.current.onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  // 高亮段落入视野（原文可达 200 KB）
  useEffect(() => {
    if (data && highlight) markRef.current?.scrollIntoView({ block: 'center' });
  }, [data, highlight]);

  const text = data?.text ?? '';
  const range = data && highlight ? quoteRange(highlight, text) : null;
  const marked = range !== null && range.end > range.start;

  return (
    <aside className="flex w-full max-w-[560px] shrink-0 flex-col border-l border-border bg-panel">
      <div className="flex items-start gap-3 border-b border-border px-5 py-4">
        <div className="min-w-0 flex-1">
          <h2 className="truncate text-base font-semibold text-ink" title={resume.file_name}>
            {t('resume.textDrawer.title', { version: resume.version })}
          </h2>
          <div className="mt-0.5 truncate text-xs text-ink-3">
            {resume.file_name} · {t('resume.upload.columns.chars', { n: data?.chars ?? resume.text_chars })}
          </div>
        </div>
        <button type="button" onClick={onClose} className="p-1 text-ink-3 hover:text-ink" title={t('common.close')}>
          <X className="h-4 w-4" />
        </button>
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto px-5 py-4">
        {error ? <div className="text-sm text-bad">{t('resume.textDrawer.loadFailed', { message: error })}</div> : null}
        {!data && !error ? <div className="text-sm text-ink-3">{t('common.loading')}</div> : null}
        {data ? (
          <>
            {data.truncated ? <div className="mb-2 rounded-md border border-warn/40 bg-warn-soft px-3 py-1.5 text-xs text-warn">{t('resume.textDrawer.truncated')}</div> : null}
            {highlight && !marked ? <div className="mb-2 text-xs text-ink-3">{t('resume.textDrawer.highlightMissing')}</div> : null}
            {data.chars === 0 ? <div className="text-sm text-ink-3">{t('resume.textDrawer.empty')}</div> : null}
            <pre className="whitespace-pre-wrap break-words font-mono text-xs leading-5 text-ink-2">
              {marked ? text.slice(0, range.start) : text}
              {marked ? (
                <mark ref={markRef} className="rounded-sm bg-warn-soft text-ink ring-1 ring-warn/50">
                  {text.slice(range.start, range.end)}
                </mark>
              ) : null}
              {marked ? text.slice(range.end) : null}
            </pre>
          </>
        ) : null}
      </div>
    </aside>
  );
}
