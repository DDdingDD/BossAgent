// 「从我的 Pi 配置导入」的展示逻辑（M6，PRD F-09-02；ADR-031）：默认勾选、提交体、文案键与结果摘要。
// 纯函数，不发请求；预览里只有打码后的 Key，这里也不产生任何含 Key 的文本。

import type { ImportCandidate, ImportCredential, ImportOutcome, ImportPick, ImportRefusal, ImportSourceKind } from '../../types';

/** 默认勾选：可导入且不与已配置 provider 冲突的候选；已存在的由用户显式勾选（勾选即覆盖）。 */
export function defaultSelection(candidates: ImportCandidate[]): Record<string, boolean> {
  return Object.fromEntries(candidates.filter((c) => c.importable && !c.exists_here).map((c) => [c.id, true]));
}

/** 提交体：按预览顺序取勾选的可导入候选；已存在的候选勾选即 `overwrite`（否则服务端只会计为 skipped）。 */
export function applyPicks(candidates: ImportCandidate[], selected: Record<string, boolean>): ImportPick[] {
  return candidates
    .filter((c) => c.importable && selected[c.id])
    .map((c) => (c.exists_here ? { id: c.id, overwrite: true } : { id: c.id }));
}

/** 勾选数量（底部按钮的「导入所选（N）」）。 */
export function selectedCount(candidates: ImportCandidate[], selected: Record<string, boolean>): number {
  return applyPicks(candidates, selected).length;
}

/** 凭据形态的文案键（`settings.import.credential.*`）。 */
export function credentialKey(credential: ImportCredential): string {
  return `settings.import.credential.${credential}`;
}

/** 不可导入原因的文案键（`settings.import.refusal.*`）；可导入返回 null。 */
export function refusalKey(refusal: ImportRefusal | undefined): string | null {
  return refusal ? `settings.import.refusal.${refusal}` : null;
}

/** 来源目录说明的文案键：缺省目录固定文案，自定义目录带路径参数。 */
export function sourceKey(kind: ImportSourceKind): string {
  return kind === 'custom' ? 'settings.import.sourceCustom' : 'settings.import.sourceDefault';
}

/** 模型列表的一行文案：优先显示名；没有模型返回 null。 */
export function modelLabel(models: ImportCandidate['models']): string | null {
  return models.length ? models.map((m) => m.name ?? m.id).join(', ') : null;
}

export type SummaryPart = { key: 'imported' | 'overwritten' | 'skipped'; ids: string[] };

/** 导入结果里非空的分项（`settings.import.part.*`），顺序固定：导入 → 覆盖 → 跳过。 */
export function summaryParts(outcome: ImportOutcome): SummaryPart[] {
  return (['imported', 'overwritten', 'skipped'] as const).map((key) => ({ key, ids: outcome[key] })).filter((part) => part.ids.length > 0);
}

/** 是否写入了自管 models.json（写入后 Pi 会重启，界面要提示等待）。 */
export function hasWrites(outcome: ImportOutcome): boolean {
  return outcome.imported.length + outcome.overwritten.length > 0;
}
