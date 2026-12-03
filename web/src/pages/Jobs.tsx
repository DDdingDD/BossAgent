// 岗位页：M1 交付（ARCH §17），M0 占位。

import { useTranslation } from 'react-i18next';
import { PlaceholderPage } from '../components/PlaceholderPage';

export function Jobs() {
  const { t } = useTranslation();
  return <PlaceholderPage name={t('app.nav.jobs')} />;
}
