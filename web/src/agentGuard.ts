// 会停止 / 重启 Pi 的操作共用：仅在流式生成时确认，用户同意后先 abort 再执行原操作。

import { api } from './api';
import type { PiStatus } from './types';

/** 返回 false 表示用户取消；abort 失败会抛错，调用方不得继续原操作。 */
export async function confirmAndAbortStreaming(status: PiStatus | null, message: string): Promise<boolean> {
  if (status !== 'streaming') return true;
  if (!window.confirm(message)) return false;
  await api.agent.abort();
  return true;
}
