// 首启引导清单的数据与可见性（M6，PRD §2.4 场景 0）：已选模型、当前方向的简历与环境检测里的 ChromeDriver 都是只读资料，
// 在挂载、切方向、Pi 回到稳定态（保存 provider 后重启）或换了模型、补偿重载（dataRevision）时重取；登录态直接用任务流的实时视图。
// 任一项取不到只让对应步骤停在「检查中」，不影响其它步骤。清单只在有明确未完成的必做步骤时显示（hasPendingWork），
// 用户点「不再提示」后按方向记住（onboarding/steps.ts）。这里不写任何业务数据。

import { useCallback, useEffect, useRef, useState } from 'react';
import { api } from '../api';
import type { useAgentStream } from '../hooks/useAgentStream';
import type { EnvToolReport, LoginStateView, ModelsResponse, PiStatus, ResumeView } from '../types';
import { deriveSteps, dismissOnboarding, hasPendingWork, isOnboardingDismissed, type OnboardingStep } from './steps';

type Stream = ReturnType<typeof useAgentStream>;

/** 一次重取的结果；`projectId` 标明属于哪个方向，切方向后旧方向的结果不作数。 */
interface Facts {
  projectId: number | null;
  models: ModelsResponse | null;
  resumes: ResumeView[] | null;
  chromedriver: EnvToolReport | null;
}

const NO_FACTS: Facts = { projectId: null, models: null, resumes: null, chromedriver: null };
const READY_LIKE: PiStatus[] = ['ready', 'no_model'];

export interface OnboardingView {
  steps: OnboardingStep[];
  /** 是否显示清单：有方向、有明确未完成的必做步骤、且这个方向没有点过「不再提示」。 */
  visible: boolean;
  dismiss: () => void;
}

export function useOnboarding(stream: Stream, projectId: number | null, loginState: LoginStateView | null): OnboardingView {
  const dataRevision = stream.dataRevision;
  const status = stream.snapshot?.status ?? null;
  const model = stream.snapshot?.model ?? null;
  const modelKey = model ? `${model.provider}/${model.id}` : null;

  // Pi 回到稳定态（provider 保存 → 重启）时重取，与设置页 ModelForm 的重取时机一致；`modelKey` 覆盖不重启 Pi 的选模型
  const [version, setVersion] = useState(0);
  const previousStatusRef = useRef<PiStatus | null>(null);
  useEffect(() => {
    const previous = previousStatusRef.current;
    previousStatusRef.current = status;
    if (previous !== null && previous !== status && status !== null && READY_LIKE.includes(status)) setVersion((v) => v + 1);
  }, [status]);

  const [facts, setFacts] = useState<Facts>(NO_FACTS);
  useEffect(() => {
    if (projectId === null) return undefined;
    let cancelled = false;
    void Promise.all([
      api.agent.models().catch(() => null),
      api.resumes.list(projectId).catch(() => null),
      api.env
        .get()
        .then((report) => report.chromedriver)
        .catch(() => null),
    ]).then(([models, resumes, chromedriver]) => {
      if (!cancelled) setFacts({ projectId, models, resumes, chromedriver });
    });
    return () => {
      cancelled = true;
    };
  }, [projectId, dataRevision, version, modelKey]);

  // 切方向后旧方向的结果不作数：等到新方向的结果到达之前各步骤都是「检查中」
  const mine = facts.projectId === projectId;
  const steps = deriveSteps({
    projectId,
    models: mine ? facts.models : null,
    loginState,
    resumes: mine ? facts.resumes : null,
    chromedriver: mine ? facts.chromedriver : null,
  });

  // 「不再提示」：点过之后记在 state 里（同时写 localStorage）；换到一个没点过的方向直接读 localStorage
  const [dismissedMark, setDismissedMark] = useState<{ projectId: number; value: boolean } | null>(null);
  const dismissed =
    dismissedMark?.projectId === projectId ? dismissedMark.value : projectId !== null && isOnboardingDismissed(window.localStorage, projectId);
  const dismiss = useCallback(() => {
    if (projectId === null) return;
    dismissOnboarding(window.localStorage, projectId);
    setDismissedMark({ projectId, value: true });
  }, [projectId]);

  const visible = projectId !== null && !dismissed && hasPendingWork(steps);
  return { steps, visible, dismiss };
}
