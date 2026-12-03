// 方向（求职方向）列表与当前方向（ARCH §9.2「方向」）。

import { useCallback, useEffect, useState } from 'react';
import { ApiError, api, errorMessage } from '../api';
import type { Project } from '../types';

export function useProjects() {
  const [projects, setProjects] = useState<Project[]>([]);
  const [current, setCurrent] = useState<Project | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);

  const reload = useCallback(async () => {
    setLoading(true);
    try {
      const [items, currentProject] = await Promise.all([
        api.projects.list(),
        api.projects.current().catch((e) => {
          // 尚无方向时 current → 404，属正常状态
          if (e instanceof ApiError && e.status === 404) return null;
          throw e;
        }),
      ]);
      setProjects(items);
      setCurrent(currentProject);
      setError(null);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload]);

  const run = useCallback(
    async (operation: () => Promise<unknown>, success?: () => void) => {
      try {
        await operation();
        await reload();
        success?.();
        return true;
      } catch (e) {
        setError(errorMessage(e));
        return false;
      }
    },
    [reload],
  );

  const create = useCallback((name: string) => run(() => api.projects.create(name)), [run]);
  const switchTo = useCallback((id: number) => run(() => api.projects.switch(id)), [run]);
  const rename = useCallback((id: number, name: string) => run(() => api.projects.rename(id, name)), [run]);
  const remove = useCallback((id: number) => run(() => api.projects.remove(id)), [run]);

  return { projects, current, projectId: current?.id ?? null, loading, error, setError, reload, create, switchTo, rename, remove };
}
