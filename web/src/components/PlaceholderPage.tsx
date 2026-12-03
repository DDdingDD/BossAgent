// 后续里程碑才交付的页面占位（岗位 / 简历 / 面试）。

import { useTranslation } from 'react-i18next';
import { PageHeader } from './PageHeader';

export function PlaceholderPage({ name }: { name: string }) {
  const { t } = useTranslation();
  return (
    <div className="flex h-full flex-col">
      <PageHeader title={name} />
      <div className="p-6 text-sm text-ink-3">{t('app.comingSoon', { name })}</div>
    </div>
  );
}
