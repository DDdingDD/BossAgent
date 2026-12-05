import { describe, expect, it } from 'vitest';
import { ApiError } from '../api';
import type { ToolRun } from '../hooks/useAgentStream';
import type { BlockView } from '../types';
import {
  BINDINGS_MAX,
  BLOCK_ID_MAX_CHARS,
  BLOCK_TEXT_MAX_CHARS,
  BLOCKS_MAX,
  blockInput,
  checkBlocks,
  draftFromView,
  draftsEqual,
  editText,
  errorBlockId,
  folderOf,
  isBlockChanged,
  isFactual,
  newBlock,
  newBlockId,
  reconcileDrafts,
  renderMarkdown,
  sameBlock,
  saveErrorKey,
  savedTailoredFromRun,
} from './tailored';

function viewBlock(overrides: Partial<BlockView> = {}): BlockView {
  return {
    block_id: 'exp',
    kind: 'experience',
    text: '五年 Rust 后端经验',
    profile_item_ids: [3, 7],
    profile_refs: ['[P-3]', '[P-7]'],
    suggestion_item_id: null,
    source_ref: null,
    content_hash: 'hash',
    ...overrides,
  };
}

const PREV: BlockView[] = [
  viewBlock({ block_id: 'name', kind: 'heading', text: '张三', profile_item_ids: [], profile_refs: [] }),
  viewBlock(),
  viewBlock({ block_id: 'skill', kind: 'skill', text: '熟悉 Kafka', profile_item_ids: [], profile_refs: [], suggestion_item_id: 2, source_ref: 'S2' }),
];

const BEL = String.fromCharCode(7);

describe('tailored blocks', () => {
  it('converts views to drafts and back to the PUT input (normalized text, optional fields omitted)', () => {
    const draft = draftFromView(PREV[2]);
    expect(draft).toEqual({ block_id: 'skill', kind: 'skill', text: '熟悉 Kafka', profile_item_ids: [], suggestion_item_id: 2 });
    expect(blockInput({ ...draft, text: '  熟悉 Kafka\r\n\r\n' })).toEqual({ block_id: 'skill', kind: 'skill', text: '熟悉 Kafka', suggestion_item_id: 2 });
    expect(blockInput(draftFromView(PREV[0]))).toEqual({ block_id: 'name', kind: 'heading', text: '张三' });
    expect(blockInput({ ...draftFromView(PREV[1]), block_id: ' exp ' })).toEqual({ block_id: 'exp', kind: 'experience', text: '五年 Rust 后端经验', profile_item_ids: [3, 7] });
  });

  it('treats a block as unchanged exactly like the server (bindings as a set, text normalized, position ignored)', () => {
    const base = draftFromView(PREV[1]);
    expect(isBlockChanged(base, PREV)).toBe(false);
    expect(isBlockChanged({ ...base, profile_item_ids: [7, 3] }, PREV)).toBe(false);
    expect(isBlockChanged({ ...base, profile_item_ids: [7, 3, 3] }, PREV)).toBe(false);
    expect(isBlockChanged({ ...base, text: `  ${base.text}\n` }, PREV)).toBe(false);
    // 上一版里位置不同但完全相同的块也算未改动
    expect(isBlockChanged(base, [PREV[1], PREV[0]])).toBe(false);
    expect(isBlockChanged({ ...base, text: `${base.text}！` }, PREV)).toBe(true);
    expect(isBlockChanged({ ...base, kind: 'project' }, PREV)).toBe(true);
    expect(isBlockChanged({ ...base, profile_item_ids: [3] }, PREV)).toBe(true);
    expect(isBlockChanged({ ...base, block_id: 'exp-2' }, PREV)).toBe(true);
    const sourced = draftFromView(PREV[2]);
    expect(isBlockChanged(sourced, PREV)).toBe(false);
    expect(isBlockChanged({ ...sourced, suggestion_item_id: null }, PREV)).toBe(true);
    expect(sameBlock(base, { ...base, profile_item_ids: [7, 3] })).toBe(true);
    expect(sameBlock(base, { ...base, profile_item_ids: [7, 3, 9] })).toBe(false);
  });

  it('compares drafts with the saved blocks position by position (reordering counts as a change)', () => {
    const drafts = PREV.map(draftFromView);
    expect(draftsEqual(drafts, PREV)).toBe(true);
    expect(draftsEqual([drafts[0], drafts[2], drafts[1]], PREV)).toBe(false);
    expect(draftsEqual(drafts.slice(0, 2), PREV)).toBe(false);
  });

  it('preserves dirty drafts on same-revision reloads and replaces them only for the same resume at a new revision', () => {
    const previous = { id: 7, revision: 2, blocks: PREV };
    const dirty = PREV.map(draftFromView);
    dirty[1].text = '尚未保存的编辑';

    expect(reconcileDrafts(previous, dirty, { ...previous })).toEqual({ drafts: dirty, revisionChanged: false });

    const nextBlocks = [viewBlock({ text: 'Agent 生成的新版本' })];
    expect(reconcileDrafts(previous, dirty, { id: 7, revision: 3, blocks: nextBlocks })).toEqual({ drafts: nextBlocks.map(draftFromView), revisionChanged: true });
    expect(reconcileDrafts(previous, dirty, { id: 8, revision: 1, blocks: nextBlocks })).toEqual({ drafts: nextBlocks.map(draftFromView), revisionChanged: false });
    expect(reconcileDrafts(previous, PREV.map(draftFromView), { id: 7, revision: 3, blocks: nextBlocks })).toEqual({
      drafts: nextBlocks.map(draftFromView),
      revisionChanged: false,
    });
    expect(reconcileDrafts(null, null, { id: 7, revision: 2, blocks: PREV })).toEqual({ drafts: PREV.map(draftFromView), revisionChanged: false });
  });

  it('flags the same format problems the server rejects', () => {
    const ok = PREV.map(draftFromView);
    expect(checkBlocks(ok, PREV)).toBeNull();
    expect(checkBlocks([], PREV)).toEqual({ blockId: null, issue: 'blocks_empty' });
    expect(checkBlocks(Array.from({ length: BLOCKS_MAX + 1 }, (_, i) => ({ ...ok[0], block_id: `b${i}`, text: 'x' })), PREV)).toEqual({
      blockId: null,
      issue: 'blocks_too_many',
    });

    const one = (block: Partial<BlockView>, prev: BlockView[] = PREV) => checkBlocks([draftFromView(viewBlock(block))], prev);
    expect(one({ block_id: '含空格' })).toEqual({ blockId: '含空格', issue: 'block_id_invalid' });
    expect(one({ block_id: 'a.b' })).toEqual({ blockId: 'a.b', issue: 'block_id_invalid' });
    expect(one({ block_id: 'x'.repeat(BLOCK_ID_MAX_CHARS + 1) })).toEqual({ blockId: 'x'.repeat(BLOCK_ID_MAX_CHARS + 1), issue: 'block_id_invalid' });
    expect(one({ block_id: 'ok-id_1' })).toBeNull();
    expect(checkBlocks([draftFromView(viewBlock({ block_id: 'dup', text: 'a' })), draftFromView(viewBlock({ block_id: 'dup', text: 'b' }))], [])).toEqual({
      blockId: 'dup',
      issue: 'block_id_duplicate',
    });
    expect(one({ kind: 'summary' })).toEqual({ blockId: 'exp', issue: 'kind_unknown' });
    expect(one({ text: '   \n ' })).toEqual({ blockId: 'exp', issue: 'text_empty' });
    expect(one({ text: '字'.repeat(BLOCK_TEXT_MAX_CHARS + 1) })).toEqual({ blockId: 'exp', issue: 'text_too_long' });
    expect(one({ text: '字'.repeat(BLOCK_TEXT_MAX_CHARS) })).toBeNull();
    expect(one({ text: `第一行${BEL}第二行` })).toEqual({ blockId: 'exp', issue: 'text_control_chars' });
    expect(one({ text: '第一行\n\t第二行　' })).toBeNull();
    expect(one({ profile_item_ids: Array.from({ length: BINDINGS_MAX + 1 }, (_, i) => i + 1) })).toEqual({ blockId: 'exp', issue: 'bindings_too_many' });
  });

  it('requires bindings only on changed factual blocks (unchanged ones are frozen, AC-07-6)', () => {
    const prev = [viewBlock({ block_id: 'cert', kind: 'cert', text: 'CET-6', profile_item_ids: [], profile_refs: [] })];
    expect(checkBlocks([draftFromView(prev[0])], prev)).toBeNull();
    expect(checkBlocks([draftFromView(prev[0])], [])).toEqual({ blockId: 'cert', issue: 'no_binding' });
    expect(checkBlocks([draftFromView(viewBlock({ block_id: 'cert', kind: 'cert', text: 'CET-6 → 改了', profile_item_ids: [], profile_refs: [] }))], prev)).toEqual({
      blockId: 'cert',
      issue: 'no_binding',
    });
    // 非事实型与建议来源块不需要绑定
    expect(checkBlocks([draftFromView(viewBlock({ block_id: 'h', kind: 'heading', text: '标题', profile_item_ids: [], profile_refs: [] }))], [])).toBeNull();
    expect(checkBlocks([draftFromView(viewBlock({ block_id: 't', kind: 'text', text: '段落', profile_item_ids: [], profile_refs: [] }))], [])).toBeNull();
    expect(checkBlocks([draftFromView(viewBlock({ block_id: 'l', kind: 'layout', text: '---', profile_item_ids: [], profile_refs: [] }))], [])).toBeNull();
    expect(checkBlocks([draftFromView(PREV[2])], [])).toBeNull();
    expect(isFactual('basic_info')).toBe(true);
    expect(isFactual('layout')).toBe(false);
  });

  it('generates non-colliding block ids for new blocks', () => {
    const blocks = [newBlock([]), draftFromView(viewBlock({ block_id: 'block_3', text: 'x' })), draftFromView(viewBlock({ block_id: 'block_4', text: 'y' }))];
    expect(blocks[0]).toEqual({ block_id: 'block_1', kind: 'text', text: '', profile_item_ids: [], suggestion_item_id: null });
    expect(newBlockId(blocks)).toBe('block_5');
    expect(newBlockId([draftFromView(viewBlock({ block_id: 'block_1', text: 'x' })), draftFromView(viewBlock({ block_id: 'block_2', text: 'y' }))])).toBe('block_3');
  });

  it('turns an edited suggestion-source block into a profile-bound block and back when the text is restored', () => {
    const drafts = PREV.map(draftFromView);
    const edited = editText(drafts, PREV, 'skill', '熟悉 Kafka 与 Pulsar');
    expect(edited[2]).toEqual({ block_id: 'skill', kind: 'skill', text: '熟悉 Kafka 与 Pulsar', profile_item_ids: [], suggestion_item_id: null });
    expect(edited[0]).toBe(drafts[0]);
    const restored = editText(drafts, PREV, 'skill', '  熟悉 Kafka \n');
    expect(restored[2].suggestion_item_id).toBe(2);
    // 档案绑定块改文本不影响来源
    expect(editText(drafts, PREV, 'exp', '新文本')[1]).toEqual({ ...drafts[1], text: '新文本' });
    expect(() => editText(drafts, PREV, 'missing', 'x')).not.toThrow();
  });

  it('renders markdown exactly like the server', () => {
    const drafts = [
      draftFromView(viewBlock({ block_id: 'h', kind: 'heading', text: '张三' })),
      draftFromView(viewBlock({ block_id: 'i', kind: 'basic_info', text: '求职意向：Rust 后端' })),
      draftFromView(viewBlock({ block_id: 'l', kind: 'layout', text: '---' })),
      draftFromView(viewBlock({ block_id: 'e', kind: 'experience', text: '第一行\n\n  第二行  \n第三行' })),
      draftFromView(viewBlock({ block_id: 'p', kind: 'project', text: '单行' })),
    ];
    expect(renderMarkdown(drafts)).toBe('## 张三\n\n求职意向：Rust 后端\n\n---\n\n- 第一行\n- 第二行\n- 第三行\n\n- 单行\n');
    expect(renderMarkdown([])).toBe('\n');
    expect(renderMarkdown([draftFromView(viewBlock({ block_id: 'e', kind: 'text', text: '  原样  ' }))])).toBe('原样\n');
  });

  it('derives the folder from the stored path (relative to HOME, "/" separated)', () => {
    expect(folderOf('projects/p_3/tailored/7-字节跳动-后端开发-resume.md')).toBe('projects/p_3/tailored');
    expect(folderOf('resume.md')).toBeNull();
    expect(folderOf('/resume.md')).toBeNull();
    expect(folderOf('')).toBeNull();
    expect(folderOf(null)).toBeNull();
  });
});

describe('tailored runs and errors', () => {
  const run = (status: ToolRun['status'], envelope?: ToolRun['envelope'], toolName = 'mcp__bossagent__save_tailored_resume'): ToolRun => ({
    toolCallId: 'c1',
    toolName,
    args: {},
    status,
    result: null,
    envelope,
  });
  const data = { id: 7, job_id: 5, job: { title: '后端', company: '字节' }, file_name: '7-字节-后端-resume.md' };

  it('recognizes a successful save_tailored_resume run', () => {
    expect(savedTailoredFromRun(run('done', { ok: true, data }))).toEqual({ resumeId: 7, jobId: 5, job: { title: '后端', company: '字节' }, fileName: '7-字节-后端-resume.md' });
    expect(savedTailoredFromRun(run('done', { ok: true, data: { ...data, job: null, file_name: undefined } }))).toEqual({ resumeId: 7, jobId: 5, job: null, fileName: '' });
    expect(savedTailoredFromRun(run('running'))).toBeNull();
    expect(savedTailoredFromRun(run('error', { ok: false, code: 'CONFIRMATION_REQUIRED', requiresConfirmation: true, preview: { action: 'a', title: 't', target: null, params: {}, impact: '', warnings: [] } }))).toBeNull();
    expect(savedTailoredFromRun(run('done', { ok: true, data: { id: 1 } }))).toBeNull();
    expect(savedTailoredFromRun(run('done', { ok: true, data }, 'mcp__bossagent__get_tailored_resume'))).toBeNull();
    expect(savedTailoredFromRun(undefined)).toBeNull();
  });

  it('maps server rejections to localized keys and points at the rejected block', () => {
    const error = (status: number, code: string, details: unknown = null) => new ApiError(status, code, 'x', details);
    expect(saveErrorKey(error(409, 'REV_CONFLICT', { expected_revision: 1, current_revision: 2 }))).toBe('conflict');
    expect(saveErrorKey(error(422, 'EVIDENCE_MISSING', { block_id: 'exp', reason: 'no_binding' }))).toBe('no_binding');
    expect(saveErrorKey(error(422, 'EVIDENCE_MISSING', { suggestion_item_id: 9, reason: 'unknown_item', block_id: 'exp' }))).toBe('unknown_item');
    expect(saveErrorKey(error(422, 'EVIDENCE_NOT_CONFIRMED', { block_id: 'exp' }))).toBe('not_confirmed');
    expect(saveErrorKey(error(422, 'EVIDENCE_STALE', { block_id: 'exp', reason: 'text_hash' }))).toBe('stale');
    expect(saveErrorKey(error(422, 'EVIDENCE_CROSS_PROJECT'))).toBe('cross_project');
    expect(saveErrorKey(error(400, 'VALIDATION', { field: 'content_blocks[0].text', reason: 'empty', block_id: 'exp' }))).toBeNull();
    expect(saveErrorKey(new Error('boom'))).toBeNull();
    expect(errorBlockId(error(422, 'EVIDENCE_MISSING', { block_id: 'exp' }))).toBe('exp');
    expect(errorBlockId(error(400, 'VALIDATION', { field: 'content_blocks', reason: 'empty' }))).toBeNull();
    expect(errorBlockId(error(500, 'INTERNAL'))).toBeNull();
    expect(errorBlockId(null)).toBeNull();
  });
});
