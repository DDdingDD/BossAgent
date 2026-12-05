// 定制简历的纯逻辑（PRD F-07-04 / F-07-05；AC-07-5 / AC-07-6）：编辑器草稿 → PUT 请求体、客户端预检、Markdown 预览。
// 服务端规则在 backend `evidence::validate_content_blocks` / `resumes::tailored::render_markdown`：这里的预检只覆盖格式规则
// （条数、block_id、类型、文本、绑定数、改动的事实型块没有绑定），证据是否仍然有效（绑定项是否已确认、建议是否仍被接受）
// 只能由服务端在保存时把关。Vitest 在 node 环境直接测试。

import { ApiError } from '../api';
import { toolBaseName } from '../agent/toolSummary';
import type { ToolRun } from '../hooks/useAgentStream';
import type { BlockView, ContentBlockInput, JobBrief, TailoredView } from '../types';
import { isRecord } from '../util';
import { isRevisionConflict, normalizeText } from './suggestions';

export type { ContentBlockInput };

export const SAVE_TAILORED_TOOL = 'save_tailored_resume';

/** 与服务端 `BLOCK_KINDS` 一致（顺序即下拉顺序）：前 7 种为事实型，须绑定已确认档案项。 */
export const BLOCK_KINDS = ['experience', 'project', 'achievement', 'skill', 'education', 'cert', 'basic_info', 'heading', 'text', 'layout'] as const;
const FACTUAL_KINDS: ReadonlySet<string> = new Set(BLOCK_KINDS.slice(0, 7));
/** 与服务端上限一致。 */
export const BLOCKS_MAX = 200;
export const BLOCK_ID_MAX_CHARS = 40;
export const BLOCK_TEXT_MAX_CHARS = 4000;
export const BINDINGS_MAX = 20;

const BLOCK_ID_RE = /^[A-Za-z0-9_-]+$/;
/** Rust `char::is_control`（Unicode Cc）：U+0000–U+001F、U+007F–U+009F；允许的换行与制表符除外。 */
function hasControlChar(text: string): boolean {
  for (const ch of text) {
    const code = ch.codePointAt(0) ?? 0;
    if (code === 10 || code === 9) continue;
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) return true;
  }
  return false;
}

export function isFactual(kind: string): boolean {
  return FACTUAL_KINDS.has(kind);
}

/** 稳定引用 `[P-<id>]`（与服务端 `profile_ref` 一致）。 */
export function profileRefText(id: number): string {
  return `[P-${id}]`;
}

/** 编辑器里的一块：服务端 `BlockView` 去掉派生字段；新建的块也是这个形状。 */
export interface BlockDraft {
  block_id: string;
  kind: string;
  text: string;
  profile_item_ids: number[];
  /** 建议来源 `S<n>` 的编号；档案绑定块 / 非事实型块为 null。 */
  suggestion_item_id: number | null;
}

export function draftFromView(block: BlockView): BlockDraft {
  return { block_id: block.block_id, kind: block.kind, text: block.text, profile_item_ids: [...block.profile_item_ids], suggestion_item_id: block.suggestion_item_id };
}

/** 与服务端 `ContentBlock::from_json` 一致：`block_id` 去首尾空白、文本规范化；没有绑定 / 建议来源的字段省略。 */
export function blockInput(block: BlockDraft): ContentBlockInput {
  const input: ContentBlockInput = { block_id: block.block_id.trim(), kind: block.kind, text: normalizeText(block.text) };
  if (block.profile_item_ids.length > 0) input.profile_item_ids = [...block.profile_item_ids];
  if (block.suggestion_item_id !== null) input.suggestion_item_id = block.suggestion_item_id;
  return input;
}

interface BlockLike {
  block_id: string;
  kind: string;
  text: string;
  profile_item_ids: number[];
  suggestion_item_id: number | null;
}

/** 与服务端 `same_block` 一致：标识 / 类型 / 文本 / 建议来源相同且绑定（不计顺序）相同。文本按规范化后比较。 */
export function sameBlock(a: BlockLike, b: BlockLike): boolean {
  if (a.block_id !== b.block_id || a.kind !== b.kind || a.suggestion_item_id !== b.suggestion_item_id) return false;
  if (normalizeText(a.text) !== normalizeText(b.text)) return false;
  const left = new Set(a.profile_item_ids);
  const right = new Set(b.profile_item_ids);
  return left.size === right.size && [...left].every((id) => right.has(id));
}

/** 与上一版里的任何一块完全相同（服务端据此跳过证据校验，AC-07-6）。 */
export function isBlockChanged(block: BlockDraft, prev: BlockView[]): boolean {
  return !prev.some((old) => sameBlock(old, block));
}

/** 草稿与服务端内容块逐位相同（顺序也相同）= 没有需要保存的改动。 */
export function draftsEqual(drafts: BlockDraft[], prev: BlockView[]): boolean {
  return drafts.length === prev.length && drafts.every((block, index) => sameBlock(block, prev[index]));
}

type DraftView = Pick<TailoredView, 'id' | 'revision' | 'blocks'>;

/** 后台重读详情时协调本地草稿：只有同一份简历的 revision 改变才作废未保存编辑。 */
export function reconcileDrafts(previous: DraftView | null, drafts: BlockDraft[] | null, latest: DraftView): { drafts: BlockDraft[]; revisionChanged: boolean } {
  const fresh = () => latest.blocks.map(draftFromView);
  if (previous === null || drafts === null || previous.id !== latest.id) return { drafts: fresh(), revisionChanged: false };
  if (draftsEqual(drafts, previous.blocks)) return { drafts: fresh(), revisionChanged: false };
  if (previous.revision === latest.revision) return { drafts, revisionChanged: false };
  return { drafts: fresh(), revisionChanged: true };
}

export type BlockIssue =
  | 'block_id_invalid'
  | 'block_id_duplicate'
  | 'kind_unknown'
  | 'text_empty'
  | 'text_too_long'
  | 'text_control_chars'
  | 'bindings_too_many'
  | 'no_binding';

export type BlocksProblem = { blockId: null; issue: 'blocks_empty' | 'blocks_too_many' } | { blockId: string; issue: BlockIssue };

/**
 * 客户端预检，与服务端 `validate_content_blocks` 的格式规则一致；`prev` 为上一版：完全相同的块不再检查绑定。
 * 按顺序列出每块的第一个问题（整体问题只有一条）；没有 → 空数组。
 */
export function blockProblems(blocks: BlockDraft[], prev: BlockView[]): BlocksProblem[] {
  if (blocks.length === 0) return [{ blockId: null, issue: 'blocks_empty' }];
  if (blocks.length > BLOCKS_MAX) return [{ blockId: null, issue: 'blocks_too_many' }];
  const problems: BlocksProblem[] = [];
  const seen = new Set<string>();
  for (const block of blocks) {
    const id = block.block_id.trim();
    if (!id || [...id].length > BLOCK_ID_MAX_CHARS || !BLOCK_ID_RE.test(id)) {
      problems.push({ blockId: block.block_id, issue: 'block_id_invalid' });
      continue;
    }
    if (seen.has(id)) problems.push({ blockId: id, issue: 'block_id_duplicate' });
    seen.add(id);
    if (!(BLOCK_KINDS as readonly string[]).includes(block.kind)) {
      problems.push({ blockId: id, issue: 'kind_unknown' });
      continue;
    }
    const text = normalizeText(block.text);
    const chars = [...text].length;
    if (chars === 0) {
      problems.push({ blockId: id, issue: 'text_empty' });
      continue;
    }
    if (chars > BLOCK_TEXT_MAX_CHARS) {
      problems.push({ blockId: id, issue: 'text_too_long' });
      continue;
    }
    if (hasControlChar(text)) {
      problems.push({ blockId: id, issue: 'text_control_chars' });
      continue;
    }
    if (block.profile_item_ids.length > BINDINGS_MAX) {
      problems.push({ blockId: id, issue: 'bindings_too_many' });
      continue;
    }
    if (isBlockChanged(block, prev) && block.suggestion_item_id === null && isFactual(block.kind) && block.profile_item_ids.length === 0) {
      problems.push({ blockId: id, issue: 'no_binding' });
    }
  }
  return problems;
}

/** 第一个预检问题（[`blockProblems`]）；没有 → null。 */
export function checkBlocks(blocks: BlockDraft[], prev: BlockView[]): BlocksProblem | null {
  return blockProblems(blocks, prev)[0] ?? null;
}

/** 新块的标识 `block_<n>`：取不与现有块冲突的最小 n（匹配字母 / 数字 / _ / -，≤ 40 字符）。 */
export function newBlockId(blocks: BlockDraft[]): string {
  const used = new Set(blocks.map((block) => block.block_id));
  let n = blocks.length + 1;
  while (used.has(`block_${n}`)) n += 1;
  return `block_${n}`;
}

export function newBlock(blocks: BlockDraft[]): BlockDraft {
  return { block_id: newBlockId(blocks), kind: 'text', text: '', profile_item_ids: [], suggestion_item_id: null };
}

/**
 * 修改一块的文本：建议来源块的文本一变就不再是批准时的文本（服务端会判为过期），自动转成档案绑定块——
 * 去掉 `suggestion_item_id`，由用户绑定已确认档案项；改回上一版的原文则恢复建议来源。
 */
export function editText(blocks: BlockDraft[], prev: BlockView[], blockId: string, text: string): BlockDraft[] {
  return blocks.map((block) => {
    if (block.block_id !== blockId) return block;
    const source = block.suggestion_item_id;
    if (source === null) return { ...block, text };
    const original = prev.find((old) => old.block_id === blockId && old.suggestion_item_id === source);
    const keep = original !== undefined && normalizeText(text) === normalizeText(original.text);
    return { ...block, text, suggestion_item_id: keep ? source : null };
  });
}

/** 与服务端 `render_markdown` 一致：heading → `## 文本`；layout / text / basic_info 原样；其余事实型每个非空行 `- 文本`；块之间空一行，末尾换行。 */
export function renderMarkdown(blocks: BlockDraft[]): string {
  const parts = blocks.map((block) => {
    const text = normalizeText(block.text);
    switch (block.kind) {
      case 'heading':
        return `## ${text}`;
      case 'layout':
      case 'text':
      case 'basic_info':
        return text;
      default:
        return text
          .split('\n')
          .filter((line) => line.trim() !== '')
          .map((line) => `- ${line.trim()}`)
          .join('\n');
    }
  });
  return `${parts.join('\n\n')}\n`;
}

/** 「打开文件位置」：文件所在目录（相对 HOME，`/` 分隔）；没有文件 → null。 */
export function folderOf(filePath: string | null): string | null {
  if (!filePath) return null;
  const index = filePath.lastIndexOf('/');
  return index > 0 ? filePath.slice(0, index) : null;
}

export interface SavedTailored {
  resumeId: number;
  jobId: number;
  /** 岗位卡片（提示文案用）；缺失时为 null。 */
  job: Pick<JobBrief, 'title' | 'company'> | null;
  fileName: string;
}

/** 一次成功落库的 `save_tailored_resume`：`data` 即 `TailoredView`，取 `id` / `job_id` / `job` / `file_name`。其他工具、预览、失败、执行中 → null。 */
export function savedTailoredFromRun(run: ToolRun | undefined): SavedTailored | null {
  if (!run || run.status !== 'done' || toolBaseName(run.toolName) !== SAVE_TAILORED_TOOL) return null;
  const data = run.envelope?.ok ? run.envelope.data : undefined;
  if (!isRecord(data) || typeof data.id !== 'number' || typeof data.job_id !== 'number') return null;
  const job = isRecord(data.job) && typeof data.job.title === 'string' && typeof data.job.company === 'string' ? { title: data.job.title, company: data.job.company } : null;
  return { resumeId: data.id, jobId: data.job_id, job, fileName: typeof data.file_name === 'string' ? data.file_name : '' };
}

/** 保存被拒时的本地化键（`resume.tailored.error.*`）；其余（400 格式错误等）直接显示服务端 message → null。 */
export function saveErrorKey(error: unknown): string | null {
  if (isRevisionConflict(error)) return 'conflict';
  if (!(error instanceof ApiError) || error.status !== 422) return null;
  switch (error.code) {
    case 'EVIDENCE_MISSING':
      return isRecord(error.details) && error.details.reason === 'unknown_item' ? 'unknown_item' : 'no_binding';
    case 'EVIDENCE_NOT_CONFIRMED':
      return 'not_confirmed';
    case 'EVIDENCE_STALE':
      return 'stale';
    case 'EVIDENCE_CROSS_PROJECT':
      return 'cross_project';
    default:
      return null;
  }
}

/** 服务端拒绝保存时指出的问题块（`details.block_id`）；没有 → null。 */
export function errorBlockId(error: unknown): string | null {
  if (!(error instanceof ApiError) || !isRecord(error.details)) return null;
  return typeof error.details.block_id === 'string' ? error.details.block_id : null;
}
