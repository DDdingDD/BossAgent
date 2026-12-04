// 批量操作的分批与取全量 id：「全部确认」要覆盖当前类型筛选之外的全部待确认项，而列表单页与 ids 单次上限都是 200，
// 所以先按游标把 id 取全，再按 200 一批提交（与服务端 `IDS_MAX` / 列表 `limit` 上限一致）。

export const IDS_MAX = 200;

export function chunk<T>(items: readonly T[], size: number): T[][] {
  const out: T[][] = [];
  for (let i = 0; i < items.length; i += size) out.push(items.slice(i, i + size));
  return out;
}

interface IdPage {
  items: ReadonlyArray<{ id: number }>;
  next_cursor: string | null;
}

/**
 * 按游标逐页收集 id，直到服务端给出空游标；游标原地重复时停止，避免死循环。
 */
export async function collectIds(fetchPage: (cursor: string | null) => Promise<IdPage>): Promise<number[]> {
  const ids: number[] = [];
  const seen = new Set<string>();
  let cursor: string | null = null;
  for (;;) {
    const page = await fetchPage(cursor);
    ids.push(...page.items.map((item) => item.id));
    if (page.next_cursor === null || seen.has(page.next_cursor)) return ids;
    seen.add(page.next_cursor);
    cursor = page.next_cursor;
  }
}
