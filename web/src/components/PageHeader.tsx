// 页面顶栏：隐藏标题栏下的拖拽区（app-drag），右侧为系统窗口控制按钮预留 144px。
// 子元素需自行加 app-no-drag 才可点击。

import type { ReactNode } from 'react';

interface PageHeaderProps {
  title: string;
  children?: ReactNode;
}

export function PageHeader({ title, children }: PageHeaderProps) {
  return (
    <header className="app-drag flex h-10 shrink-0 items-center gap-3 border-b border-border bg-panel px-4 pr-36">
      <div className="app-no-drag flex min-w-0 items-center gap-2 text-sm font-medium text-ink">{title}</div>
      {children ? <div className="app-no-drag ml-auto flex items-center gap-2">{children}</div> : null}
    </header>
  );
}
