// 档案项编辑器（PRD F-03-04 / F-03-06 / F-07-04）：手动新增 / 编辑 / 合并 / 拆分 四种模式共用一个表单。
// detail 是类型相关的 JSON 对象（形状由技能约定，见 resume-match SKILL.md），这里以 JSON 文本编辑，
// 前置校验与 Rust `validate_new` 一致：标题 1–200 字、detail 为对象且紧凑序列化 ≤ 8 KB、熟练度仅 skill 可填。
// 「我确认这段经历属实」用带预填的 create 模式：以对话为来源建档（`source=conversation` + `source_ref`）。

import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { LoaderCircle, Plus, X } from 'lucide-react';
import { api, errorMessage } from '../../api';
import { DETAIL_MAX_BYTES, LABEL_MAX_CHARS, PROFILE_KINDS, PROFICIENCIES, SPLIT_PARTS, parseDetailJson } from '../../profile/display';
import type { ConversationPreset } from '../../resumes/suggestions';
import { BUTTON, HINT, INPUT, LABEL, PRIMARY, SECTION, SELECT } from '../../profile/styles';
import type { ProfileItem } from '../../types';
import { Modal } from '../Modal';

export type { ConversationPreset };

export type EditorState =
  | { mode: 'create'; preset?: ConversationPreset }
  | { mode: 'edit'; item: ProfileItem }
  | { mode: 'merge'; items: ProfileItem[] }
  | { mode: 'split'; item: ProfileItem };

interface ProfileItemModalProps {
  editor: EditorState;
  projectId: number;
  onClose: () => void;
  /** 保存成功（父组件关闭编辑器、刷新列表并提示）；create 模式带新建的项。 */
  onSaved: (message: string, item?: ProfileItem) => void;
}

interface Part {
  label: string;
  proficiency: string;
  detailText: string;
}

const { min: SPLIT_MIN, max: SPLIT_MAX } = SPLIT_PARTS;

const blankPart = (): Part => ({ label: '', proficiency: '', detailText: '{}' });

/** 标题 / 熟练度 / 详情文本取自已有项（合并取首项）。 */
const partFrom = (item: ProfileItem): Part => ({
  label: item.label,
  proficiency: item.proficiency ?? '',
  detailText: JSON.stringify(item.detail, null, 2),
});

function initialParts(editor: EditorState): Part[] {
  switch (editor.mode) {
    case 'edit':
      return [partFrom(editor.item)];
    case 'merge':
      return [partFrom(editor.items[0])];
    case 'split':
      return [blankPart(), blankPart()];
    default:
      return editor.preset ? [{ label: editor.preset.label, proficiency: '', detailText: JSON.stringify(editor.preset.detail, null, 2) }] : [blankPart()];
  }
}

function initialKind(editor: EditorState): string {
  switch (editor.mode) {
    case 'edit':
      return editor.item.kind;
    case 'merge':
      return editor.items[0].kind;
    case 'split':
      return editor.item.kind;
    default:
      return editor.preset?.kind ?? 'skill';
  }
}

export function ProfileItemModal({ editor, projectId, onClose, onSaved }: ProfileItemModalProps) {
  const { t } = useTranslation();
  // 编辑器关闭后以新的 editor 重挂载（父组件按需卸载），初始值只取一次
  const [kind, setKind] = useState(() => initialKind(editor));
  const [parts, setParts] = useState<Part[]>(() => initialParts(editor));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const isSplit = editor.mode === 'split';
  const kindLocked = editor.mode !== 'create';
  const isSkill = kind === 'skill';
  const editResets = editor.mode === 'edit' && editor.item.status !== 'pending';
  const preset = editor.mode === 'create' ? editor.preset : undefined;

  const updatePart = (index: number, patch: Partial<Part>) => {
    setParts((prev) => prev.map((part, i) => (i === index ? { ...part, ...patch } : part)));
  };

  const save = async () => {
    const built: { label: string; detail: Record<string, unknown>; proficiency: string | null }[] = [];
    for (const part of parts) {
      const label = part.label.trim();
      if (!label) {
        setError(t('resume.editor.labelRequired'));
        return;
      }
      if ([...label].length > LABEL_MAX_CHARS) {
        setError(t('resume.editor.labelTooLong', { max: LABEL_MAX_CHARS }));
        return;
      }
      const detail = parseDetailJson(part.detailText);
      if (detail === null) {
        setError(t('resume.editor.detailInvalid'));
        return;
      }
      if (new TextEncoder().encode(JSON.stringify(detail)).length > DETAIL_MAX_BYTES) {
        setError(t('resume.editor.detailTooLarge', { max: DETAIL_MAX_BYTES }));
        return;
      }
      built.push({ label, detail, proficiency: isSkill ? part.proficiency || null : null });
    }

    setBusy(true);
    setError(null);
    try {
      let message: string;
      let created: ProfileItem | undefined;
      switch (editor.mode) {
        case 'create': {
          // 对话来源带上定位信息；其余手动项由服务端填 `{by:"user", at}`
          const origin = preset ? { source: 'conversation' as const, source_ref: preset.source_ref } : { source: 'manual' as const };
          created = await api.profile.create({ kind, ...built[0], ...origin }, projectId);
          message = t('resume.editor.saved.create');
          break;
        }
        case 'edit':
          await api.profile.patch(editor.item.id, built[0], projectId);
          message = t('resume.editor.saved.edit');
          break;
        case 'merge':
          await api.profile.merge({ ids: editor.items.map((item) => item.id), ...built[0] }, projectId);
          message = t('resume.editor.saved.merge');
          break;
        case 'split':
          await api.profile.split(editor.item.id, built, projectId);
          message = t('resume.editor.saved.split', { n: built.length });
          break;
      }
      onSaved(message, created);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  const renderPart = (part: Part, index: number) => (
    <div key={index} className="space-y-3 rounded-lg border border-border bg-canvas p-3">
      {isSplit ? (
        <div className="flex items-center justify-between">
          <div className={SECTION}>{t('resume.editor.partTitle', { n: index + 1 })}</div>
          {parts.length > SPLIT_MIN ? (
            <button type="button" disabled={busy} onClick={() => setParts((prev) => prev.filter((_, i) => i !== index))} className="p-1 text-ink-3 hover:text-bad" title={t('resume.editor.removePart')}>
              <X className="h-4 w-4" />
            </button>
          ) : null}
        </div>
      ) : null}
      <label className="block">
        <span className={LABEL}>{t('resume.editor.label')}</span>
        <input value={part.label} onChange={(event) => updatePart(index, { label: event.target.value })} placeholder={t('resume.editor.labelPlaceholder')} className={INPUT} />
      </label>
      {isSkill ? (
        <label className="block">
          <span className={LABEL}>{t('resume.editor.proficiency')}</span>
          <select value={part.proficiency} onChange={(event) => updatePart(index, { proficiency: event.target.value })} className={SELECT}>
            <option value="">{t('resume.editor.proficiencyNone')}</option>
            {PROFICIENCIES.map((level) => (
              <option key={level} value={level}>
                {level}
              </option>
            ))}
          </select>
        </label>
      ) : null}
      <label className="block">
        <span className={LABEL}>{t('resume.editor.detail')}</span>
        <textarea
          value={part.detailText}
          onChange={(event) => updatePart(index, { detailText: event.target.value })}
          rows={6}
          spellCheck={false}
          className={`${INPUT} font-mono text-xs leading-5`}
        />
        <span className={HINT}>{t('resume.editor.detailHint')}</span>
      </label>
    </div>
  );

  return (
    <Modal
      title={t(preset ? 'resume.editor.confirmFactTitle' : `resume.editor.${editor.mode}Title`)}
      onClose={onClose}
      wide
      footer={
        <div className="flex items-center justify-end gap-2">
          {error ? <span className="mr-auto text-xs text-bad">{error}</span> : null}
          <button type="button" disabled={busy} onClick={onClose} className={BUTTON}>
            {t('common.cancel')}
          </button>
          <button type="button" disabled={busy} onClick={() => void save()} className={PRIMARY}>
            {busy ? <LoaderCircle className="h-3.5 w-3.5 animate-spin" /> : null}
            {t('common.save')}
          </button>
        </div>
      }
    >
      <div className="space-y-4">
        {preset ? <div className="text-xs text-ink-2">{t('resume.editor.confirmFactHint')}</div> : null}
        {editor.mode === 'merge' ? (
          <div className="text-xs text-ink-2">{t('resume.editor.mergeFrom', { n: editor.items.length })}：{editor.items.map((item) => item.ref).join(' ')}</div>
        ) : null}
        {editResets ? <div className="text-xs text-warn">{t('resume.editor.editResetsStatus')}</div> : null}
        {isSplit ? <div className="text-xs text-ink-3">{t('resume.editor.splitHint', { min: SPLIT_MIN, max: SPLIT_MAX })}</div> : null}

        <label className="block">
          <span className={LABEL}>{t('resume.editor.kind')}</span>
          <select value={kind} disabled={kindLocked} onChange={(event) => setKind(event.target.value)} className={SELECT}>
            {PROFILE_KINDS.map((key) => (
              <option key={key} value={key}>
                {t(`resume.items.kind.${key}`)}
              </option>
            ))}
          </select>
          {kindLocked ? <span className={HINT}>{t('resume.editor.kindLocked')}</span> : null}
        </label>

        {parts.map(renderPart)}

        {isSplit && parts.length < SPLIT_MAX ? (
          <button type="button" disabled={busy} onClick={() => setParts((prev) => [...prev, blankPart()])} className={BUTTON}>
            <Plus className="h-3.5 w-3.5" />
            {t('resume.editor.addPart')}
          </button>
        ) : null}
      </div>
    </Modal>
  );
}
