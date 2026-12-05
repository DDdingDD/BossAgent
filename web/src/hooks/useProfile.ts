// 档案项列表（PRD F-03-04 / F-03-06）：按状态 Tab + 类型筛选分页读取 GET /api/profile/items。
// `/ws/agent` 的 `profile.updated`（本页操作与 Agent 写入都会发出）到达时重拉已加载范围，计数随之校准。

import { useCallback, useEffect, useRef, useState } from 'react';
import { api, errorMessage } from '../api';
import type { ProfileCounts, ProfileItem, ProfileStatus } from '../types';

export interface ProfileQuery {
  status: ProfileStatus;
  /** 空串 = 全部类型。 */
  kind: string;
}

/** 首页页长；刷新时按已加载行数重拉（服务端上限 200）。 */
export const PROFILE_PAGE_SIZE = 50;
const PAGE_LIMIT_MAX = 200;

export interface ProfileList {
  items: ProfileItem[];
  /** 三种状态的项数（随每次列表响应更新）。 */
  counts: ProfileCounts | null;
  nextCursor: string | null;
  loading: boolean;
  loadingMore: boolean;
  error: string | null;
  /** 本页写操作成功后调用。 */
  reload: () => void;
  loadMore: () => Promise<void>;
}

export function useProfile(projectId: number | null, query: ProfileQuery, updatedSeq: number | null, dataRevision: number): ProfileList {
  const [items, setItems] = useState<ProfileItem[]>([]);
  const [counts, setCounts] = useState<ProfileCounts | null>(null);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [nonce, setNonce] = useState(0);
  // 换筛选 / 方向后迟到的首页 / 翻页响应不得混入新列表
  const generationRef = useRef(0);
  const cursorRef = useRef<string | null>(null);
  const loadedRef = useRef(0);
  const queryKeyRef = useRef('');
  cursorRef.current = nextCursor;

  const { status, kind } = query;
  const queryKey = `${projectId ?? '-'}|${status}|${kind}`;

  useEffect(() => {
    const generation = ++generationRef.current;
    const queryChanged = queryKeyRef.current !== queryKey;
    queryKeyRef.current = queryKey;
    // 换筛选 / 方向：清空旧列表；只是刷新（事件 / 本页操作）时保留旧列表，避免闪空
    if (queryChanged) {
      setItems([]);
      loadedRef.current = 0;
      setNextCursor(null);
    }
    if (projectId === null) {
      setCounts(null);
      setError(null);
      setLoading(false);
      return undefined;
    }
    // 刷新按已加载行数重拉，避免翻过多页后一有变更就缩回首页
    const limit = queryChanged ? PROFILE_PAGE_SIZE : Math.min(PAGE_LIMIT_MAX, Math.max(PROFILE_PAGE_SIZE, loadedRef.current));
    let cancelled = false;
    setLoading(true);
    api.profile
      .list({ status, kind: kind || undefined, limit }, projectId)
      .then((page) => {
        if (cancelled || generation !== generationRef.current) return;
        setItems(page.items);
        loadedRef.current = page.items.length;
        setCounts(page.counts);
        setNextCursor(page.next_cursor);
        setError(null);
        setLoading(false);
      })
      .catch((e: unknown) => {
        if (cancelled || generation !== generationRef.current) return;
        setError(errorMessage(e));
        setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [projectId, status, kind, queryKey, updatedSeq, dataRevision, nonce]);

  const reload = useCallback(() => setNonce((n) => n + 1), []);

  const loadMore = useCallback(async () => {
    const cursor = cursorRef.current;
    const generation = generationRef.current;
    if (projectId === null || cursor === null) return;
    setLoadingMore(true);
    try {
      const page = await api.profile.list({ status, kind: kind || undefined, cursor, limit: PROFILE_PAGE_SIZE }, projectId);
      if (generation !== generationRef.current) return;
      setItems((previous) => {
        // 翻页期间若已有变更导致重拉，以服务端为准去重
        const seen = new Set(previous.map((item) => item.id));
        return [...previous, ...page.items.filter((item) => !seen.has(item.id))];
      });
      loadedRef.current += page.items.length;
      setCounts(page.counts);
      setNextCursor(page.next_cursor);
    } catch (e) {
      if (generation === generationRef.current) setError(errorMessage(e));
    } finally {
      setLoadingMore(false);
    }
  }, [projectId, status, kind]);

  return { items, counts, nextCursor, loading, loadingMore, error, reload, loadMore };
}
