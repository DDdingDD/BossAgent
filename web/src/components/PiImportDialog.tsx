// 「从我的 Pi 配置导入」对话框（M6，PRD F-09-02；ADR-031）：两步——只读预览（勾选 provider）→ 确认导入。
// 只读用户自己安装的 Pi 目录（缺省 ~/.pi/agent），把选中节点复制到自管 models.json；界面上只出现打码后的 Key，
// OAuth 登录会话与未设置的环境变量模板给出去因说明。确有写入时 Pi 随之重启（与表单保存一致）。

import { useCallback, useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { FolderSearch, LoaderCircle } from 'lucide-react';
import { api, errorMessage } from '../api';
import { confirmAndAbortStreaming } from '../agentGuard';
import type { ImportCandidate, ImportOutcome, ImportPreview, PiStatus } from '../types';
import { Modal } from './Modal';
import { applyPicks, credentialKey, defaultSelection, hasWrites, modelLabel, refusalKey, selectedCount, sourceKey, summaryParts } from './settings/piImport';

const BUTTON = 'inline-flex items-center gap-1 rounded-md border border-border bg-raised px-3 py-1.5 text-sm text-ink-2 hover:bg-hover hover:text-ink disabled:cursor-default disabled:opacity-50';
const PRIMARY = 'inline-flex items-center gap-1 rounded-md bg-accent px-3 py-1.5 text-sm font-medium text-white hover:bg-accent-hover disabled:cursor-default disabled:opacity-50';
const TAG = 'rounded px-1.5 py-0.5 text-xs';
const WARN_BOX = 'rounded-md border border-warn/40 bg-warn-soft px-3 py-2 text-sm text-warn';

interface PiImportDialogProps {
  status: PiStatus | null;
  onClose: () => void;
  /** 已有 provider 写入自管 models.json（Pi 随之重启）；模型表单据此刷新 provider / 模型列表。 */
  onImported: (message: string) => void;
}

export function PiImportDialog({ status, onClose, onImported }: PiImportDialogProps) {
  const { t } = useTranslation();
  /** 输入框里的目录（空白 = 缺省 `~/.pi/agent`）；`appliedSource` 是当前预览实际用的目录。 */
  const [sourceDir, setSourceDir] = useState('');
  const [appliedSource, setAppliedSource] = useState('');
  const [preview, setPreview] = useState<ImportPreview | null>(null);
  const [selected, setSelected] = useState<Record<string, boolean>>({});
  const [loading, setLoading] = useState(false);
  const [applying, setApplying] = useState(false);
  const [outcome, setOutcome] = useState<ImportOutcome | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async (dir: string) => {
    setLoading(true);
    setError(null);
    setOutcome(null);
    try {
      const view = await api.agent.importPreview(dir);
      setAppliedSource(dir);
      setPreview(view);
      setSelected(defaultSelection(view.candidates));
    } catch (e) {
      setPreview(null);
      setError(errorMessage(e));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load('');
  }, [load]);

  const apply = async () => {
    if (!preview || loading || applying) return;
    setApplying(true);
    setError(null);
    try {
      // 写 models.json 后 Pi 会重启：流式生成中先确认并停止（与表单保存一致）
      if (!(await confirmAndAbortStreaming(status, t('common.interruptStreamingConfirm')))) return;
      const result = await api.agent.importApply(applyPicks(preview.candidates, selected), appliedSource);
      setOutcome(result);
      if (hasWrites(result)) onImported(t('settings.import.done'));
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setApplying(false);
    }
  };

  const count = preview ? selectedCount(preview.candidates, selected) : 0;
  const busy = loading || applying;

  const refusalText = (candidate: ImportCandidate): string | null => {
    const key = refusalKey(candidate.refusal);
    return key ? t(key, candidate.missing_env.length ? { names: candidate.missing_env.join(', ') } : {}) : null;
  };

  return (
    <Modal
      title={t('settings.import.title')}
      onClose={onClose}
      wide
      footer={
        outcome ? (
          <div className="flex items-center justify-end gap-2">
            <button type="button" onClick={onClose} className={PRIMARY} autoFocus>
              {t('common.close')}
            </button>
          </div>
        ) : (
          <div className="flex items-center justify-end gap-2">
            <button type="button" onClick={onClose} className={BUTTON}>
              {t('common.cancel')}
            </button>
            <button type="button" disabled={busy || count === 0} onClick={() => void apply()} className={PRIMARY}>
              {applying ? <LoaderCircle className="h-4 w-4 animate-spin" /> : null}
              {applying ? t('settings.import.applying') : t('settings.import.apply', { n: count })}
            </button>
          </div>
        )
      }
    >
      <p className="text-sm leading-6 text-ink-2">{t('settings.import.intro')}</p>

      <div className="mt-3 flex items-end gap-2">
        <label className="flex-1 text-sm">
          <span className="mb-1 block text-ink-2">{t('settings.import.sourceLabel')}</span>
          <input
            value={sourceDir}
            disabled={busy}
            placeholder={t('settings.import.sourcePlaceholder')}
            onChange={(event) => setSourceDir(event.target.value)}
            className="w-full rounded-md border border-border bg-canvas px-2 py-1.5 font-mono text-ink"
          />
        </label>
        <button type="button" disabled={busy || sourceDir.trim() === appliedSource.trim()} onClick={() => void load(sourceDir.trim())} className={BUTTON}>
          <FolderSearch className="h-4 w-4" />
          {t('settings.import.reload')}
        </button>
      </div>

      {preview ? (
        <div className="mt-2 text-xs text-ink-3">{t(sourceKey(preview.source_kind), { dir: preview.source_dir })}</div>
      ) : null}

      {loading ? <div className="mt-4 text-sm text-ink-3">{t('settings.import.loading')}</div> : null}

      {outcome ? (
        <div className="mt-4 space-y-2">
          {summaryParts(outcome).map((part) => (
            <div key={part.key} className="rounded-md border border-border bg-canvas px-3 py-2 text-sm text-ink">
              {t(`settings.import.part.${part.key}`, { n: part.ids.length, ids: part.ids.join(', ') })}
            </div>
          ))}
          {hasWrites(outcome) ? <div className={WARN_BOX}>{t('settings.import.restartHint')}</div> : null}
        </div>
      ) : preview ? (
        <>
          {preview.candidates.length === 0 ? <div className="mt-4 text-sm text-ink-3">{t('settings.import.empty')}</div> : null}
          <ul className="mt-4 divide-y divide-border rounded-md border border-border">
            {preview.candidates.map((candidate) => {
              const refusal = refusalText(candidate);
              const models = modelLabel(candidate.models);
              return (
                <li key={candidate.id} className="flex items-start gap-3 px-3 py-2 text-sm">
                  <input
                    type="checkbox"
                    className="mt-1"
                    disabled={!candidate.importable || busy}
                    checked={!!selected[candidate.id]}
                    onChange={(event) => setSelected((s) => ({ ...s, [candidate.id]: event.target.checked }))}
                  />
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="font-mono text-ink">{candidate.id}</span>
                      {candidate.name ? <span className="text-ink-2">{candidate.name}</span> : null}
                      {candidate.builtin ? <span className={`${TAG} bg-raised text-ink-3`}>{t('settings.providerBuiltin')}</span> : null}
                      <span className={`${TAG} ${candidate.credential === 'oauth' || candidate.credential === 'none' ? 'bg-raised text-ink-3' : 'bg-accent-soft text-accent'}`}>
                        {t(credentialKey(candidate.credential))}
                      </span>
                      {candidate.api_key_masked ? <span className="font-mono text-xs text-ink-2">{candidate.api_key_masked}</span> : null}
                      {candidate.exists_here ? <span className={`${TAG} bg-warn-soft text-warn`}>{t('settings.import.existsHere')}</span> : null}
                    </div>
                    <div className="mt-0.5 flex flex-wrap gap-x-3 gap-y-0.5 text-xs text-ink-3">
                      {candidate.base_url ? <span className="font-mono">{candidate.base_url}</span> : null}
                      {candidate.api ? <span className="font-mono">{candidate.api}</span> : null}
                      {models ? <span>{t('settings.import.models', { models })}</span> : null}
                    </div>
                    {refusal ? <div className="mt-1 text-xs text-warn">{refusal}</div> : null}
                  </div>
                </li>
              );
            })}
          </ul>
        </>
      ) : null}

      {error ? <div className="mt-3 rounded-md border border-bad/40 bg-bad-soft px-3 py-2 text-sm text-bad">{error}</div> : null}
    </Modal>
  );
}
