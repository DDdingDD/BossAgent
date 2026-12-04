// 通用对话框（登录 BOSS / 采集配置）：遮罩 + 居中面板；Esc 或点击遮罩关闭。
// 系统窗口控制按钮由 Electron 原生绘制在网页之上，固定定位的遮罩不会盖住它们。

import { useEffect, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { X } from 'lucide-react';

interface ModalProps {
  title: string;
  onClose: () => void;
  children: ReactNode;
  /** 底部操作区（按钮 / 提示）。 */
  footer?: ReactNode;
  /** 宽版（表单）；默认为窄版（说明 / 确认）。 */
  wide?: boolean;
}

export function Modal({ title, onClose, children, footer, wide }: ModalProps) {
  const { t } = useTranslation();

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [onClose]);

  return (
    <div
      className="app-no-drag fixed inset-0 z-40 flex items-center justify-center bg-black/40 p-6"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div role="dialog" aria-modal="true" aria-label={title} className={`flex max-h-full w-full flex-col rounded-xl border border-border bg-panel shadow-xl ${wide ? 'max-w-3xl' : 'max-w-lg'}`}>
        <div className="flex shrink-0 items-center gap-3 border-b border-border px-5 py-3">
          <h2 className="min-w-0 flex-1 text-base font-semibold text-ink">{title}</h2>
          <button type="button" onClick={onClose} className="p-1 text-ink-3 hover:text-ink" title={t('common.close')}>
            <X className="h-4 w-4" />
          </button>
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto px-5 py-4">{children}</div>
        {footer ? <div className="shrink-0 border-t border-border px-5 py-3">{footer}</div> : null}
      </div>
    </div>
  );
}
