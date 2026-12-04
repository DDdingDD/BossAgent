// 候选状态机（与 Rust `jobs/candidates.rs` 的 `CANDIDATE_TRANSITIONS` 逐条一致，ARCH §10.7）：
// 抽屉的状态下拉只列可迁入的状态；新加入只能选非终态；closed / skipped 为终态。
// 服务端仍会校验（非法 → 400 VALIDATION{reachable}），这里只是不让用户点到必然被拒的选项。

export const CANDIDATE_STATUSES = ['new', 'triaging', 'shortlisted', 'applied', 'interviewing', 'closed', 'skipped'] as const;
export type CandidateStatusKey = (typeof CANDIDATE_STATUSES)[number];

/** `(当前状态 → 可迁入的状态)`；不在表里的状态为终态。 */
export const CANDIDATE_TRANSITIONS: Readonly<Record<string, readonly CandidateStatusKey[]>> = {
  new: ['triaging'],
  triaging: ['shortlisted', 'skipped'],
  shortlisted: ['applied', 'closed'],
  applied: ['interviewing'],
  interviewing: ['closed'],
};

/** 备注上限（Unicode 码点数），与服务端 `NOTE_MAX_CHARS` 一致。 */
export const NOTE_MAX_CHARS = 500;

export function reachable(current: string): readonly CandidateStatusKey[] {
  return CANDIDATE_TRANSITIONS[current] ?? [];
}

export function isTerminal(status: string): boolean {
  return reachable(status).length === 0;
}

/** 新加入候选可选的状态（非终态）。 */
export const INITIAL_STATUSES: readonly CandidateStatusKey[] = CANDIDATE_STATUSES.filter((status) => !isTerminal(status));

/** 是否为服务端认可的状态值。 */
export function isCandidateStatus(status: string): status is CandidateStatusKey {
  return (CANDIDATE_STATUSES as readonly string[]).includes(status);
}

/** 状态文案的 i18n key（`jobs.candidate.status.<status>`）。 */
export function statusLabelKey(status: string): string {
  return `jobs.candidate.status.${status}`;
}

/** 迁移是否合法（与 Rust `transition` 一致）：目标须合法；已有记录只能迁到可达状态（原状态不变 = 只改备注）；新建只能非终态。 */
export function canTransition(current: string | null, target: string): boolean {
  if (!isCandidateStatus(target)) return false;
  if (current === null) return !isTerminal(target);
  return current === target || reachable(current).includes(target);
}

/** Unicode Cc（Rust `char::is_control`）：U+0000–U+001F、U+007F–U+009F。 */
function isControlChar(ch: string): boolean {
  const code = ch.charCodeAt(0);
  return code < 0x20 || (code >= 0x7f && code <= 0x9f);
}

/** 备注规范化（与服务端 `parse_note` 一致）：裁剪空白；空白视为清空；超过上限或含控制字符（含换行）→ 非法。 */
export function normalizeNote(text: string): { note: string | null } | { invalid: 'too_long' | 'control' } {
  const trimmed = text.trim();
  if (!trimmed) return { note: null };
  if ([...trimmed].length > NOTE_MAX_CHARS) return { invalid: 'too_long' };
  if ([...trimmed].some(isControlChar)) return { invalid: 'control' };
  return { note: trimmed };
}
