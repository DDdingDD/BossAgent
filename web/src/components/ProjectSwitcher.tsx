// 侧栏方向切换器：当前方向 + 下拉列表（切换 / 重命名 / 删除 / 新建）。

import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Check, ChevronDown, FolderOpen, Pencil, Plus, Trash2, X } from 'lucide-react';
import { errorMessage } from '../api';
import { confirmAndAbortStreaming } from '../agentGuard';
import type { useProjects } from '../hooks/useProjects';
import type { PiStatus } from '../types';

interface ProjectSwitcherProps {
  projects: ReturnType<typeof useProjects>;
  status: PiStatus;
}

export function ProjectSwitcher({ projects, status }: ProjectSwitcherProps) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const [creating, setCreating] = useState(false);
  const [name, setName] = useState('');
  const [renaming, setRenaming] = useState<number | null>(null);
  const [draft, setDraft] = useState('');
  const [confirming, setConfirming] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);
  const rootRef = useRef<HTMLDivElement>(null);

  const reset = () => {
    setOpen(false);
    setCreating(false);
    setRenaming(null);
    setConfirming(null);
    setName('');
  };

  // 点击组件外部关闭下拉
  useEffect(() => {
    if (!open) return undefined;
    const onPointerDown = (event: MouseEvent) => {
      if (!rootRef.current?.contains(event.target as Node)) reset();
    };
    window.addEventListener('mousedown', onPointerDown);
    return () => window.removeEventListener('mousedown', onPointerDown);
  }, [open]);

  const submitCreate = async () => {
    const trimmed = name.trim();
    if (!trimmed || busy) return;
    setBusy(true);
    const ok = await projects.create(trimmed);
    setBusy(false);
    if (ok) reset();
  };

  const submitRename = async (id: number) => {
    const trimmed = draft.trim();
    if (!trimmed || busy) return;
    setBusy(true);
    const ok = await projects.rename(id, trimmed);
    setBusy(false);
    if (ok) reset();
  };

  const switchProject = async (id: number) => {
    if (busy) return;
    setBusy(true);
    try {
      if (!(await confirmAndAbortStreaming(status, t('common.interruptStreamingConfirm')))) return;
      const ok = await projects.switchTo(id);
      if (ok) reset();
    } catch (e) {
      projects.setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  const remove = async (id: number) => {
    setBusy(true);
    const ok = await projects.remove(id);
    setBusy(false);
    if (ok) reset();
  };

  return (
    <div ref={rootRef} className="relative border-t border-border px-2 py-2">
      <button
        type="button"
        onClick={() => (open ? reset() : setOpen(true))}
        className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm text-ink hover:bg-hover"
        title={t('project.switch')}
      >
        <FolderOpen className="h-4 w-4 shrink-0 text-ink-3" />
        <span className="min-w-0 flex-1 truncate">{projects.current?.name ?? t('project.none')}</span>
        <ChevronDown className={`h-3.5 w-3.5 shrink-0 text-ink-3 transition-transform ${open ? 'rotate-180' : ''}`} />
      </button>

      {open ? (
        <div className="absolute inset-x-2 top-full z-20 mt-1 overflow-hidden rounded-lg border border-border bg-panel shadow-lg">
          <div className="max-h-64 overflow-y-auto">
            {projects.projects.length === 0 ? <div className="px-3 py-2 text-xs text-ink-3">{t('common.none')}</div> : null}
            {projects.projects.map((project) => (
              <div key={project.id} className="group flex items-center pr-1 text-sm">
                {renaming === project.id ? (
                  <div className="flex flex-1 items-center gap-1 px-2 py-1">
                    <input
                      autoFocus
                      value={draft}
                      onChange={(event) => setDraft(event.target.value)}
                      onKeyDown={(event) => {
                        if (event.key === 'Enter') void submitRename(project.id);
                        else if (event.key === 'Escape') reset();
                      }}
                      placeholder={t('project.newName')}
                      className="min-w-0 flex-1 rounded border border-border bg-canvas px-2 py-0.5 text-sm text-ink"
                    />
                    <button type="button" disabled={busy} onClick={() => void submitRename(project.id)} className="p-1 text-ok" title={t('common.save')}>
                      <Check className="h-3.5 w-3.5" />
                    </button>
                    <button type="button" onClick={reset} className="p-1 text-ink-3" title={t('common.cancel')}>
                      <X className="h-3.5 w-3.5" />
                    </button>
                  </div>
                ) : (
                  <>
                    <button
                      type="button"
                      disabled={busy || project.is_current}
                      onClick={() => void switchProject(project.id)}
                      className={`flex min-w-0 flex-1 items-center gap-2 px-2 py-1.5 text-left ${project.is_current ? 'text-accent' : 'text-ink-2'} disabled:cursor-default`}
                    >
                      <Check className={`h-3.5 w-3.5 shrink-0 ${project.is_current ? '' : 'invisible'}`} />
                      <span className="truncate">{project.name}</span>
                      {project.is_current ? <span className="ml-auto text-xs text-ink-3">{t('project.current')}</span> : null}
                    </button>
                    {confirming === project.id ? (
                      <button type="button" disabled={busy} onClick={() => void remove(project.id)} className="rounded px-1.5 py-0.5 text-xs text-bad hover:bg-bad-soft">
                        {t('session.deleteConfirm')}
                      </button>
                    ) : (
                      <span className="hidden shrink-0 items-center group-hover:flex">
                        <button type="button" onClick={() => { setRenaming(project.id); setDraft(project.name); }} className="p-1 text-ink-3 hover:text-ink" title={t('project.rename')}>
                          <Pencil className="h-3.5 w-3.5" />
                        </button>
                        {!project.is_current ? (
                          <button type="button" onClick={() => setConfirming(project.id)} className="p-1 text-ink-3 hover:text-bad" title={t('common.delete')}>
                            <Trash2 className="h-3.5 w-3.5" />
                          </button>
                        ) : null}
                      </span>
                    )}
                  </>
                )}
              </div>
            ))}
          </div>
          <div className="border-t border-border">
            {creating ? (
              <div className="flex items-center gap-1 p-2">
                <input
                  autoFocus
                  value={name}
                  onChange={(event) => setName(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter') void submitCreate();
                    else if (event.key === 'Escape') reset();
                  }}
                  placeholder={t('project.namePlaceholder')}
                  className="min-w-0 flex-1 rounded border border-border bg-canvas px-2 py-1 text-sm text-ink"
                />
                <button type="button" disabled={busy || !name.trim()} onClick={() => void submitCreate()} className="rounded bg-accent px-2 py-1 text-xs font-medium text-white hover:bg-accent-hover disabled:opacity-50">
                  {t('project.create')}
                </button>
              </div>
            ) : (
              <button type="button" onClick={() => setCreating(true)} className="flex w-full items-center gap-2 px-3 py-2 text-left text-sm text-accent hover:bg-hover">
                <Plus className="h-3.5 w-3.5" />
                {t('project.create')}
              </button>
            )}
          </div>
          {projects.error ? <div className="px-3 pb-2 text-xs text-bad">{projects.error}</div> : null}
        </div>
      ) : null}
    </div>
  );
}
