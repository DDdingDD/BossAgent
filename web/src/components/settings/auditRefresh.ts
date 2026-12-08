import type { Ticket } from '../../types';

/** 设置页诊断与审计共用的刷新信号：resolved 票据仍留在 map 中，因此必须包含状态而不只是数量。 */
export function confirmationStateVersion(confirmations: Record<string, Ticket>): string {
  return Object.values(confirmations)
    .map((ticket) => `${ticket.id}:${ticket.status}`)
    .sort()
    .join('|');
}

/** 单调请求代际；筛选变化、刷新和卸载都会使旧响应失效。 */
export function createLatestRequestGate() {
  let generation = 0;
  return {
    next(): number {
      generation += 1;
      return generation;
    },
    isCurrent(candidate: number): boolean {
      return candidate === generation;
    },
    invalidate(): void {
      generation += 1;
    },
  };
}
