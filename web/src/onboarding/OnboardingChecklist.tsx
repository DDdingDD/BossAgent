// 对话页顶部的首启 / 安装引导清单（M6，PRD §2.4 场景 0 · F-09-01）：必做步骤（选择模型 → 登录 BOSS → 上传简历）没做完时显示，
// 下一步突出并带一句说明，其余未完成的只给入口；ChromeDriver 是可选项（仅页面通道的招呼 / 消息需要），不计入完成。
// 「去处理」：设置页（模型表单在最上方）/ 当前方向的登录对话框（LoginDialog）/ 简历页「档案」标签。清单本身不写任何业务数据，
// 「不再提示」只写 localStorage（按方向，onboarding/steps.ts）；判定与取数都在 onboarding/steps.ts 与 useOnboarding.ts。

import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Check, Circle, CircleDot, ListChecks, LoaderCircle, X } from 'lucide-react';
import type { LoginStateView } from '../types';
import { LoginDialog } from '../components/LoginDialog';
import { nextStep, remainingCount, type OnboardingStep, type OnboardingTarget } from './steps';
import type { OnboardingView } from './useOnboarding';

interface OnboardingChecklistProps {
  onboarding: OnboardingView;
  /** 当前方向（清单只在有方向时渲染）。 */
  projectId: number;
  /** 当前方向的实时登录态（`tasks.loginState`），登录对话框用。 */
  loginState: LoginStateView | null;
  onOpenSettings: () => void;
  /** 简历页「档案」标签（上传入口在那里）。 */
  onOpenProfile: () => void;
  onNotice: (message: string) => void;
}

const BUTTON = 'shrink-0 rounded-md border border-border bg-raised px-2 py-1 text-xs text-ink-2 hover:bg-hover hover:text-ink';
const PRIMARY = 'shrink-0 rounded-md bg-accent px-2.5 py-1 text-xs font-medium text-white hover:bg-accent-hover';

export function OnboardingChecklist({ onboarding, projectId, loginState, onOpenSettings, onOpenProfile, onNotice }: OnboardingChecklistProps) {
  const { t } = useTranslation();
  const [loginOpen, setLoginOpen] = useState(false);

  const next = nextStep(onboarding.steps);
  const open = (target: OnboardingTarget) => {
    if (target === 'settings') onOpenSettings();
    else if (target === 'profile') onOpenProfile();
    else if (target === 'login') setLoginOpen(true);
    // `create`：没有方向时对话页显示的是创建卡片，不渲染清单
  };

  if (!onboarding.visible) return null;

  return (
    <section className="mx-6 mt-3 rounded-lg border border-border bg-panel px-4 py-3 text-sm" data-testid="onboarding-checklist">
      <div className="flex items-center gap-2">
        <ListChecks className="h-4 w-4 shrink-0 text-accent" />
        <span className="font-medium text-ink">{t('onboarding.title', { n: remainingCount(onboarding.steps) })}</span>
        <button type="button" onClick={onboarding.dismiss} className="ml-auto inline-flex items-center gap-1 text-xs text-ink-3 hover:text-ink" title={t('onboarding.dismissHint')}>
          <X className="h-3.5 w-3.5" />
          {t('onboarding.dismiss')}
        </button>
      </div>
      <ol className="mt-2 grid gap-x-6 gap-y-2 sm:grid-cols-2">
        {onboarding.steps.map((item) => (
          <StepRow key={item.id} step={item} next={next?.id === item.id} onOpen={open} />
        ))}
      </ol>
      {loginOpen ? (
        <LoginDialog
          projectId={projectId}
          loginState={loginState?.project_id === projectId ? loginState : null}
          onClose={() => setLoginOpen(false)}
          onStarted={() => {
            setLoginOpen(false);
            onNotice(t('login.started'));
          }}
        />
      ) : null}
    </section>
  );
}

function StepRow({ step, next, onOpen }: { step: OnboardingStep; next: boolean; onOpen: (target: OnboardingTarget) => void }) {
  const { t } = useTranslation();
  const title = t(`onboarding.step.${step.id}`);
  // ChromeDriver 未就绪时优先显示环境检测给出的指引（找不到 / 读不到版本 / 大版本不一致），其余用固定说明
  const hint = step.note ?? t(`onboarding.hint.${step.id}`);
  return (
    <li className={`flex items-start gap-2 ${next ? 'text-ink' : 'text-ink-2'}`} title={step.state === 'todo' ? hint : undefined}>
      {step.state === 'done' ? (
        <Check className="mt-0.5 h-4 w-4 shrink-0 text-ok" />
      ) : step.state === 'unknown' ? (
        <LoaderCircle className="mt-0.5 h-4 w-4 shrink-0 animate-spin text-ink-3" />
      ) : next ? (
        <CircleDot className="mt-0.5 h-4 w-4 shrink-0 text-accent" />
      ) : (
        <Circle className="mt-0.5 h-4 w-4 shrink-0 text-ink-3" />
      )}
      <span className="min-w-0 flex-1">
        <span className={next ? 'font-medium' : undefined}>
          {step.state === 'done' ? <s>{title}</s> : title}
          {step.optional ? <span className="ml-1.5 rounded-full bg-raised px-1.5 py-0.5 text-xs text-ink-3">{t('onboarding.optional')}</span> : null}
        </span>
        {step.state === 'unknown' ? <span className="ml-2 text-xs text-ink-3">{t('onboarding.checking')}</span> : null}
        {next && step.state === 'todo' ? <span className="block text-xs text-ink-3">{hint}</span> : null}
      </span>
      {step.state === 'todo' ? (
        <button type="button" onClick={() => onOpen(step.target)} className={next ? PRIMARY : BUTTON}>
          {t(`onboarding.go.${step.target}`)}
        </button>
      ) : null}
    </li>
  );
}
