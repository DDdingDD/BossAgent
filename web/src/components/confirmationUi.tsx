// 确认卡片的共用展示：票据状态徽标与剩余秒数（ConfirmationCard 与平台写卡片 PlatformWriteCard 共用，避免两个卡片互相引用）。

import { useEffect, useState } from 'react';
import type { TicketStatus } from '../types';

export const TICKET_STATUS_STYLE: Record<TicketStatus, string> = {
  pending: 'bg-warn-soft text-warn',
  approved: 'bg-accent-soft text-accent',
  rejected: 'bg-bad-soft text-bad',
  consumed: 'bg-ok-soft text-ok',
  expired: 'bg-raised text-ink-3',
};

export function useRemainingSeconds(expiresAt: string): number | null {
  const [remaining, setRemaining] = useState<number | null>(() => Math.max(0, Math.floor((Date.parse(expiresAt) - Date.now()) / 1000)));
  useEffect(() => {
    const timer = window.setInterval(() => setRemaining(Math.max(0, Math.floor((Date.parse(expiresAt) - Date.now()) / 1000))), 1000);
    return () => window.clearInterval(timer);
  }, [expiresAt]);
  return Number.isNaN(Date.parse(expiresAt)) ? null : remaining;
}

/** `m:ss` 倒计时（仅 pending 且时间可解析时）。 */
export function remainingText(remaining: number | null, pending: boolean): string {
  if (remaining === null || !pending) return '';
  return ` (${Math.floor(remaining / 60)}:${String(remaining % 60).padStart(2, '0')})`;
}
