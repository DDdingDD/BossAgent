// 设置页的数值输入框（附录 F 的 int 键）：标签 + 输入 + 说明；输入不合法时说明换成红色的问题提示。

import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import type { NumberProblem } from './settingInputs';

interface NumberSettingFieldProps {
  label: ReactNode;
  hint: ReactNode;
  value: string;
  min: number;
  max: number;
  problem: NumberProblem | undefined;
  onChange: (value: string) => void;
}

export function NumberSettingField({ label, hint, value, min, max, problem, onChange }: NumberSettingFieldProps) {
  const { t } = useTranslation();
  return (
    <label className="block text-sm">
      <span className="mb-1 block text-ink-2">{label}</span>
      <input
        type="number"
        min={min}
        max={max}
        step={1}
        value={value}
        onChange={(event) => onChange(event.target.value)}
        className={`w-full min-w-0 rounded-md border bg-canvas px-2 py-1.5 font-mono text-sm text-ink ${problem ? 'border-bad' : 'border-border'}`}
      />
      {problem ? (
        <span className="mt-1 block text-xs text-bad">
          {problem === 'outOfRange' ? t('settings.numberOutOfRange', { min, max }) : problem === 'empty' ? t('settings.numberEmpty') : t('settings.numberNotInteger')}
        </span>
      ) : (
        <span className="mt-1 block text-xs text-ink-3">{hint}</span>
      )}
    </label>
  );
}
