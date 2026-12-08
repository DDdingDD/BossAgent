// 自动重试折叠（M6 阶段 B，ARCH §9.3 / §16）：Pi 自动重试会在实时流里留下连续多条 `stopReason === "error"` 的助手消息，
// 不折叠的话一次失败会显示成好几个错误气泡。折叠只在渲染时做——`useAgentStream` 的 `state.messages` 始终是原始列表。
// 两条路径的可见结果一致（每次失败的提问只有一条错误条目），但输入不同：实时流带着每一次失败的尝试；重新加载走的
// `GET /api/agent/messages` 返回 Pi 的模型上下文投影，Pi 1.6 在每次自动重试前用 `context_edit` 把失败的那条从投影里去掉
// （原始会话文件里仍然留着），所以历史里一次失败只剩最后一条，没有可折叠的重试次数。
// 规则：一串连续的错误消息后面跟着正常的助手回复 → 全部折叠到那条回复上；位于列表末尾、紧接用户消息、
// 或后面是用户中止的那条 → 只留最后一条作为可见的错误条目。只输出 user / assistant（与消息列表的可见范围一致），
// 其余消息原样保留。Vitest 在 node 环境直接测试。

import type { PiMessage } from '../types';

export interface FoldedMessage {
  message: PiMessage;
  /** 折叠进这一条的失败消息数（不含这一条自己；0 = 没有折叠）。 */
  foldedErrors: number;
  /** 被折叠的最后一条错误的原文（只有折叠到正常回复时才有值）。 */
  foldedError: string;
}

function isErrorEntry(message: PiMessage): boolean {
  return message.role === 'assistant' && message.stopReason === 'error';
}

/** 重试最终换来的那条回复（出错的、被用户中止的不算）。 */
function isSettledReply(message: PiMessage): boolean {
  return message.role === 'assistant' && message.stopReason !== 'error' && message.stopReason !== 'aborted';
}

export function foldRetries(messages: PiMessage[]): FoldedMessage[] {
  const items: FoldedMessage[] = [];
  let run: PiMessage[] = [];
  const flush = (next: FoldedMessage | null) => {
    if (run.length === 0) return;
    const last = run[run.length - 1];
    if (next && isSettledReply(next.message)) {
      // 这一串失败最终换来了正常回复
      next.foldedErrors = run.length;
      next.foldedError = last.errorMessage ?? '';
    } else {
      // 列表末尾 / 用户插话或中止之前：只留最后一条
      items.push({ message: last, foldedErrors: run.length - 1, foldedError: '' });
    }
    run = [];
  };
  for (const message of messages) {
    if (message.role !== 'user' && message.role !== 'assistant') continue;
    if (isErrorEntry(message)) {
      run.push(message);
      continue;
    }
    const item: FoldedMessage = { message, foldedErrors: 0, foldedError: '' };
    flush(item);
    items.push(item);
  }
  flush(null);
  return items;
}
