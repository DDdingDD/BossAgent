// 证据徽标（PRD F-07-04 / F-07-05；AC-07-5）：定制简历内容块的依据——档案绑定 `[P-n]`（点击切到档案页定位）
// 与建议来源 `S<n>`（已接受且文本未变的建议条目）。没有依据的事实型块显示警示，保存前的预检会拦下（resumes/tailored.ts）。

import { useTranslation } from 'react-i18next';
import { CHIP } from '../../profile/styles';
import { isFactual, profileRefText } from '../../resumes/tailored';

interface EvidenceBadgeProps {
  kind: string;
  profileItemIds: number[];
  suggestionItemId: number | null;
  /** 点击 `[P-n]`：切到档案页定位。 */
  onProfileRef: (id: number) => void;
}

export function EvidenceBadge({ kind, profileItemIds, suggestionItemId, onProfileRef }: EvidenceBadgeProps) {
  const { t } = useTranslation();
  if (profileItemIds.length === 0 && suggestionItemId === null) {
    return <span className={`text-xs ${isFactual(kind) ? 'text-warn' : 'text-ink-3'}`}>{isFactual(kind) ? t('resume.tailored.unbound') : t('resume.tailored.noEvidence')}</span>;
  }
  return (
    <span className="flex flex-wrap items-center gap-1">
      {suggestionItemId !== null ? (
        <span className={`${CHIP} border-accent/60 font-mono text-accent`} title={t('resume.tailored.sourceHint')}>
          {`S${suggestionItemId}`}
        </span>
      ) : null}
      {profileItemIds.map((id) => (
        <button key={id} type="button" onClick={() => onProfileRef(id)} className={`${CHIP} font-mono text-accent hover:border-accent`} title={t('resume.focus.locate')}>
          {profileRefText(id)}
        </button>
      ))}
    </span>
  );
}
