import { describe, expect, it } from 'vitest';
import { IDS_MAX, chunk, collectIds } from './batch';

describe('chunk', () => {
  it('splits into fixed-size batches and keeps the remainder', () => {
    expect(chunk([1, 2, 3, 4, 5], 2)).toEqual([[1, 2], [3, 4], [5]]);
    expect(chunk([], IDS_MAX)).toEqual([]);
    expect(chunk([1], IDS_MAX)).toEqual([[1]]);
  });

  it('never exceeds the server ids limit', () => {
    const ids = Array.from({ length: IDS_MAX * 2 + 7 }, (_, i) => i + 1);
    const batches = chunk(ids, IDS_MAX);
    expect(batches).toHaveLength(3);
    expect(batches.every((batch) => batch.length <= IDS_MAX)).toBe(true);
    expect(batches.flat()).toEqual(ids);
  });
});

describe('collectIds', () => {
  it('follows cursors until the server returns null', async () => {
    const pages: Record<string, { items: { id: number }[]; next_cursor: string | null }> = {
      first: { items: [{ id: 1 }, { id: 2 }], next_cursor: 'skill|2' },
      'skill|2': { items: [{ id: 3 }], next_cursor: 'skill|3' },
      'skill|3': { items: [{ id: 4 }, { id: 5 }], next_cursor: null },
    };
    const visited: (string | null)[] = [];
    const ids = await collectIds(async (cursor) => {
      visited.push(cursor);
      return pages[cursor === null ? 'first' : cursor];
    });
    expect(ids).toEqual([1, 2, 3, 4, 5]);
    expect(visited).toEqual([null, 'skill|2', 'skill|3']);
  });

  it('stops when the cursor stops advancing', async () => {
    const ids = await collectIds(async () => ({ items: [{ id: 7 }], next_cursor: 'same' }));
    expect(ids).toEqual([7, 7]);
  });

  it('returns an empty list for an empty result', async () => {
    expect(await collectIds(async () => ({ items: [], next_cursor: null }))).toEqual([]);
  });
});
