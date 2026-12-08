// 当前方向的会话未读数（M6，PRD F-06；ARCH §9.2 `GET /api/conversations/unread`）：挂载 / 切方向 / 任一 `conversation.update` /
// 补偿重载 / 会话相关工具结束后重取快照。抽屉成功读到会话详情（REST 读在服务端标记已读）后乐观清掉该岗位并立刻重取——
// 更早发出的快照可能还带着它的未读，作废掉；同一快照里其它岗位的变化由重取补回。Agent 经 MCP 读取不推进水位，这里没有别的清除。

import { useCallback, useEffect, useRef, useState } from 'react';
import { api } from '../api';
import { applyUnreadSnapshot, clearUnread, conversationRunsKey, type UnreadMap } from '../conversations/unread';
import type { useAgentStream } from './useAgentStream';

type Stream = ReturnType<typeof useAgentStream>;

interface UnreadState {
  projectId: number | null;
  unread: UnreadMap;
}

export interface ConversationUnreadView {
  /** 岗位 id → 未读条数（只含 > 0 的）；没有方向、或切方向后新快照到达前为空。 */
  unread: UnreadMap;
  /** 抽屉成功读到会话详情后调用：服务端已标记该岗位已读。 */
  markRead: (jobId: number) => void;
}

export function useConversationUnread(stream: Stream, projectId: number | null): ConversationUnreadView {
  const conversationUpdated = stream.conversationUpdated;
  const dataRevision = stream.dataRevision;
  const runsKey = conversationRunsKey(stream.toolRuns);
  const requestRef = useRef(0);
  const projectIdRef = useRef(projectId);
  projectIdRef.current = projectId;
  const [state, setState] = useState<UnreadState>({ projectId: null, unread: {} });

  const load = useCallback(() => {
    const generation = ++requestRef.current;
    const target = projectIdRef.current;
    if (target === null) {
      setState({ projectId: null, unread: {} });
      return;
    }
    api.conversations
      .unread(target)
      .then((items) => {
        if (generation !== requestRef.current) return;
        setState({ projectId: target, unread: applyUnreadSnapshot(items) });
      })
      .catch(() => {
        // 未读只是提示：取不到就不显示，等下一次触发
      });
  }, []);

  useEffect(() => {
    load();
    return () => {
      // 依赖变化 / 卸载后迟到的快照不再写入
      requestRef.current += 1;
    };
  }, [load, projectId, conversationUpdated, dataRevision, runsKey]);

  const markRead = useCallback(
    (jobId: number) => {
      const target = projectIdRef.current;
      setState((previous) => (previous.projectId === target ? { ...previous, unread: clearUnread(previous.unread, jobId) } : previous));
      load();
    },
    [load],
  );

  return { unread: state.projectId === projectId ? state.unread : {}, markRead };
}
