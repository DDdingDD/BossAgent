// 模型配置表单（ADR-021）：provider / API Key / Base URL / 模型 id → PUT /api/agent/providers/:id →
// 等 Pi 重启 → GET /api/agent/models → PUT /api/agent/model。Key 只提交不回显；明示发送范围（PRD §11.2）。
// 入口「从我的 Pi 配置导入」（ADR-031）打开 PiImportDialog，导入写入后同样等 Pi 重启再刷新。

import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Check, FolderDown, LoaderCircle, Trash2 } from 'lucide-react';
import { api, errorMessage } from '../api';
import { confirmAndAbortStreaming } from '../agentGuard';
import type { PiStatus, ProviderModel, ProviderUpsertBody, ProviderView } from '../types';
import { PiImportDialog } from './PiImportDialog';

const CUSTOM = '__custom__';
const API_TYPES = ['openai-completions', 'openai-responses', 'anthropic-messages', 'google-generative-ai', 'openai-codex-responses'] as const;
const BUSY_STATUSES: PiStatus[] = ['spawning', 'switching', 'stopping'];

const sleep = (ms: number) => new Promise((resolve) => window.setTimeout(resolve, ms));

function parseModelsText(text: string): ProviderModel[] {
  return text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean)
    .map((line) => {
      const [id, ...rest] = line.split('|').map((part) => part.trim());
      return rest.length ? { id, name: rest.join('|') } : { id };
    });
}

function modelsToText(models: ProviderModel[]): string {
  return models.map((model) => (model.name ? `${model.id}|${model.name}` : model.id)).join('\n');
}

interface ModelFormProps {
  status: PiStatus | null;
  /** Pi 就绪状态变化时触发刷新（provider 保存后 Pi 会重启）。 */
  statusVersion: number;
  onMessage: (message: string) => void;
}

export function ModelForm({ status, statusVersion, onMessage }: ModelFormProps) {
  const { t } = useTranslation();
  const [builtin, setBuiltin] = useState<string[]>([]);
  const [providers, setProviders] = useState<ProviderView[]>([]);
  const [current, setCurrent] = useState<string | null>(null);
  const [models, setModels] = useState<{ provider: string; id: string; name: string }[]>([]);
  const [form, setForm] = useState({ provider: builtin[0] ?? 'anthropic', customId: '', apiKey: '', clearKey: false, baseUrl: '', apiType: 'openai-completions' as string, modelsText: '' });
  const [phase, setPhase] = useState<'idle' | 'saving' | 'waiting'>('idle');
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<string | null>(null);
  const [importing, setImporting] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const data = await api.agent.providers();
      setBuiltin(data.builtin);
      setProviders(data.providers);
    } catch (e) {
      setError(errorMessage(e));
    }
    try {
      const list = await api.agent.models();
      setModels(list.models.map((m) => ({ provider: m.provider, id: m.id, name: m.name })));
      setCurrent(list.current);
    } catch {
      // Pi 未运行（Idle / Crashed）：列表留空
      setModels([]);
      setCurrent(null);
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh, statusVersion]);

  // 切换 provider 时预填已保存的非敏感字段（providers 刷新不覆盖正在编辑的内容）
  const lastProviderRef = useRef(form.provider);
  useEffect(() => {
    if (lastProviderRef.current === form.provider) return;
    lastProviderRef.current = form.provider;
    if (form.provider === CUSTOM) return;
    const provider = providers.find((p) => p.id === form.provider);
    setForm((f) => ({ ...f, customId: '', apiKey: '', clearKey: false, baseUrl: provider?.base_url ?? '', apiType: provider?.api ?? 'openai-completions', modelsText: modelsToText(provider?.models ?? []) }));
  }, [form.provider, providers]);

  const providerId = form.provider === CUSTOM ? form.customId.trim() : form.provider;
  const saved = providers.find((p) => p.id === providerId);
  const isBuiltin = builtin.includes(providerId);

  const save = async () => {
    if (phase !== 'idle' || deleting) return;
    setError(null);
    setNotice(null);
    if (!providerId) {
      setError(t('settings.providerId'));
      return;
    }
    const body: ProviderUpsertBody = {};
    if (form.clearKey) body.clear_api_key = true;
    else if (form.apiKey.trim()) body.api_key = form.apiKey.trim();
    if (!isBuiltin) {
      body.base_url = form.baseUrl.trim();
      body.api = form.apiType;
    }
    const list = parseModelsText(form.modelsText);
    if (list.length > 0) body.models = list;

    setPhase('saving');
    try {
      if (!(await confirmAndAbortStreaming(status, t('common.interruptStreamingConfirm')))) return;
      await api.agent.upsertProvider(providerId, body);
      setForm((f) => ({ ...f, apiKey: '', clearKey: false }));
      setNotice(t('settings.providerSaved'));
      onMessage(t('settings.providerSaved'));
      setPhase('waiting');
      // Pi 无热重载：写 models.json 后重启，等待状态稳定再取模型列表
      const deadline = Date.now() + 30_000;
      while (Date.now() < deadline) {
        try {
          const snap = await api.agent.state();
          if (!BUSY_STATUSES.includes(snap.status)) break;
        } catch {
          break;
        }
        await sleep(500);
      }
      await refresh();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setPhase('idle');
    }
  };

  const useModel = async (provider: string, id: string) => {
    const key = `${provider}/${id}`;
    setSelected(key);
    setError(null);
    try {
      await api.agent.setModel(provider, id);
      onMessage(t('settings.modelSelected', { model: `${provider}/${id}` }));
      await refresh();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setSelected(null);
    }
  };

  const removeProvider = async (id: string) => {
    if (phase !== 'idle' || deleting) return;
    setDeleting(id);
    setError(null);
    setNotice(null);
    try {
      if (!(await confirmAndAbortStreaming(status, t('common.interruptStreamingConfirm')))) return;
      await api.agent.deleteProvider(id);
      await refresh();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setDeleting(null);
    }
  };

  const waiting = phase !== 'idle' || deleting !== null;

  return (
    <section className="rounded-xl border border-border bg-panel p-5">
      <h2 className="text-base font-semibold text-ink">{t('settings.sectionModel')}</h2>
      <p className="mt-1 text-xs text-ink-3">{t('settings.privacy')}</p>

      <div className="mt-4 grid gap-3 md:grid-cols-2">
        <label className="text-sm">
          <span className="mb-1 block text-ink-2">{t('settings.provider')}</span>
          <select
            value={form.provider}
            disabled={waiting}
            onChange={(event) => setForm((f) => ({ ...f, provider: event.target.value }))}
            className="w-full rounded-md border border-border bg-canvas px-2 py-1.5 text-ink"
          >
            {[...builtin, ...(providers.filter((p) => !p.builtin).map((p) => p.id).filter((id) => !builtin.includes(id)))].map((id) => (
              <option key={id} value={id}>{id}</option>
            ))}
            <option value={CUSTOM}>{t('settings.providerCustom')}</option>
          </select>
        </label>
        {form.provider === CUSTOM ? (
          <label className="text-sm">
            <span className="mb-1 block text-ink-2">{t('settings.providerId')}</span>
            <input value={form.customId} disabled={waiting} onChange={(event) => setForm((f) => ({ ...f, customId: event.target.value }))} className="w-full rounded-md border border-border bg-canvas px-2 py-1.5 font-mono text-ink" />
          </label>
        ) : null}
        <label className="text-sm md:col-span-2">
          <span className="mb-1 block text-ink-2">
            {t('settings.apiKey')}
            {saved ? <span className="ml-2 text-xs text-ink-3">{saved.api_key_set ? t('settings.apiKeySet', { masked: saved.api_key_masked ?? '••••' }) : t('settings.apiKeyUnset')}</span> : null}
          </span>
          <input
            type="password"
            autoComplete="off"
            value={form.apiKey}
            disabled={waiting || form.clearKey}
            onChange={(event) => setForm((f) => ({ ...f, apiKey: event.target.value }))}
            className="w-full rounded-md border border-border bg-canvas px-2 py-1.5 font-mono text-ink"
          />
        </label>
        {saved?.api_key_set ? (
          <label className="flex items-center gap-2 text-sm text-ink-2 md:col-span-2">
            <input type="checkbox" checked={form.clearKey} disabled={waiting || form.apiKey.length > 0} onChange={(event) => setForm((f) => ({ ...f, clearKey: event.target.checked }))} />
            {t('settings.apiKeyClear')}
          </label>
        ) : null}
        {!isBuiltin ? (
          <>
            <label className="text-sm">
              <span className="mb-1 block text-ink-2">{t('settings.baseUrl')}</span>
              <input value={form.baseUrl} disabled={waiting} placeholder="https://api.example.com/v1" onChange={(event) => setForm((f) => ({ ...f, baseUrl: event.target.value }))} className="w-full rounded-md border border-border bg-canvas px-2 py-1.5 font-mono text-ink" />
            </label>
            <label className="text-sm">
              <span className="mb-1 block text-ink-2">{t('settings.apiType')}</span>
              <select value={form.apiType} disabled={waiting} onChange={(event) => setForm((f) => ({ ...f, apiType: event.target.value }))} className="w-full rounded-md border border-border bg-canvas px-2 py-1.5 font-mono text-ink">
                {API_TYPES.map((type) => <option key={type} value={type}>{type}</option>)}
              </select>
            </label>
          </>
        ) : null}
        <label className="text-sm md:col-span-2">
          <span className="mb-1 block text-ink-2">{t('settings.models')}</span>
          <textarea value={form.modelsText} disabled={waiting} rows={3} onChange={(event) => setForm((f) => ({ ...f, modelsText: event.target.value }))} className="w-full rounded-md border border-border bg-canvas px-2 py-1.5 font-mono text-xs text-ink" />
          <span className="mt-1 block text-xs text-ink-3">{t('settings.modelsHint')}</span>
        </label>
      </div>

      <div className="mt-3 flex flex-wrap items-center gap-3">
        <button type="button" disabled={waiting} onClick={() => void save()} className="inline-flex items-center gap-1.5 rounded-md bg-accent px-3 py-1.5 text-sm font-medium text-white hover:bg-accent-hover disabled:opacity-50">
          {phase !== 'idle' ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : null}
          {phase === 'waiting' ? t('settings.providerSaved') : phase === 'saving' ? t('settings.saving') : t('settings.saveProvider')}
        </button>
        <button type="button" disabled={waiting} onClick={() => setImporting(true)} className="inline-flex items-center gap-1.5 rounded-md border border-border bg-raised px-3 py-1.5 text-sm text-ink-2 hover:bg-hover hover:text-ink disabled:opacity-50">
          <FolderDown className="h-3.5 w-3.5" />
          {t('settings.import.open')}
        </button>
      </div>

      {importing ? (
        <PiImportDialog
          status={status}
          onClose={() => setImporting(false)}
          onImported={(message) => {
            setNotice(message);
            onMessage(message);
            void refresh();
          }}
        />
      ) : null}

      <div className="mt-5 border-t border-border pt-4">
        <div className="text-sm text-ink-2">
          {t('settings.currentModel')}: <span className="font-mono text-ink">{current ?? t('settings.noModelSelected')}</span>
        </div>
        {models.length === 0 ? (
          <div className="mt-2 rounded-md border border-warn/40 bg-warn-soft px-3 py-2 text-sm text-ink-2">{status && BUSY_STATUSES.includes(status) ? t('settings.providerSaved') : t('settings.modelListEmpty')}</div>
        ) : (
          <ul className="mt-2 max-h-72 divide-y divide-border overflow-y-auto rounded-md border border-border">
            {models.map((model) => {
              const key = `${model.provider}/${model.id}`;
              const active = current === key;
              return (
                <li key={key} className="flex items-center gap-2 px-3 py-1.5 text-sm">
                  <span className="font-mono text-ink-2">{model.provider}/{model.id}</span>
                  {model.name ? <span className="truncate text-xs text-ink-3">{model.name}</span> : null}
                  <button
                    type="button"
                    disabled={!!selected}
                    onClick={() => void useModel(model.provider, model.id)}
                    className={`ml-auto inline-flex items-center gap-1 rounded-md px-2 py-0.5 text-xs font-medium ${active ? 'bg-ok-soft text-ok' : 'bg-accent-soft text-accent hover:bg-accent hover:text-white'}`}
                  >
                    {selected === key ? <LoaderCircle className="h-3 w-3 animate-spin" /> : active ? <Check className="h-3 w-3" /> : null}
                    {active ? t('status.ready') : t('settings.useModel')}
                  </button>
                </li>
              );
            })}
          </ul>
        )}
      </div>

      {providers.length > 0 ? (
        <div className="mt-5 border-t border-border pt-4">
          <div className="text-sm font-medium text-ink">{t('settings.sectionProviders')}</div>
          <ul className="mt-2 space-y-1">
            {providers.map((provider) => (
              <li key={provider.id} className="flex items-center gap-2 text-sm">
                <span className="font-mono text-ink">{provider.id}</span>
                {provider.builtin ? <span className="text-xs text-ink-3">{t('settings.providerBuiltin')}</span> : provider.base_url ? <span className="truncate font-mono text-xs text-ink-3">{provider.base_url}</span> : null}
                <span className={`text-xs ${provider.api_key_set ? 'text-ok' : 'text-ink-3'}`}>{provider.api_key_set ? provider.api_key_masked : t('settings.apiKeyUnset')}</span>
                <span className="text-xs text-ink-3">· {t('settings.modelCount', { count: provider.models.length })}</span>
                <button type="button" disabled={waiting} onClick={() => void removeProvider(provider.id)} className="ml-auto rounded p-1 text-ink-3 hover:bg-bad-soft hover:text-bad" title={t('settings.deleteProvider')}>
                  {deleting === provider.id ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : <Trash2 className="h-3.5 w-3.5" />}
                </button>
              </li>
            ))}
          </ul>
        </div>
      ) : null}

      {notice ? <div className="mt-3 text-sm text-ok">{notice}</div> : null}
      {error ? <div className="mt-3 text-sm text-bad">{error}</div> : null}
    </section>
  );
}
