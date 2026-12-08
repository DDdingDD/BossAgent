// 首启 / 安装引导清单的纯函数（M6，PRD §2.4 场景 0 · F-09-01）：把当前方向、已选模型、登录态、简历与环境检测折成一份有序清单。
// 只做判定，不发请求；「去处理」要去的位置由 `target` 说明，跳转由对话页 / App 执行。ChromeDriver 是可选项（仅页面通道的
// 招呼 / 消息需要），不计入完成。「不再提示」按方向记在 localStorage（`bossagent.onboarding.dismissed.<project_id>`）。

import type { EnvToolReport, LoginStateView, ResumeView } from '../types';

export type OnboardingStepId = 'project' | 'model' | 'login' | 'resume' | 'chromedriver';
/** `create` = 对话页的方向创建卡片；`settings` / `profile` = 切页；`login` = 打开登录对话框。 */
export type OnboardingTarget = 'create' | 'settings' | 'profile' | 'login';
/** `done` 已完成；`todo` 未完成；`unknown` = 资料还没到（或取不到），既不提示也不给入口，等下一次重取。 */
export type OnboardingState = 'done' | 'todo' | 'unknown';

export interface OnboardingStep {
  id: OnboardingStepId;
  state: OnboardingState;
  /** 可选步骤：不计入完成，清单在必做步骤全部完成后即隐藏。 */
  optional: boolean;
  target: OnboardingTarget;
  /** 环境检测给出的指引原样带回（目前只有 ChromeDriver：找不到、读不到版本或大版本与 Chrome 不一致）；没有则为 null。 */
  note: string | null;
}

export interface OnboardingInput {
  /** 当前方向；null = 还没有方向（此时只看得出第一步）。 */
  projectId: number | null;
  /** `GET /api/agent/models`（已选模型）；null = 尚未取得。 */
  models: { current: string | null } | null;
  /** 当前方向的登录态（`/ws/tasks` 快照）；null = 尚未到达。 */
  loginState: LoginStateView | null;
  /** 当前方向的简历列表；null = 尚未取得。 */
  resumes: ResumeView[] | null;
  /** 环境检测里的 ChromeDriver；null = 尚未取得。与环境检测的 `all_ok` 同一规则：找到且没有指引才算可用。 */
  chromedriver: Pick<EnvToolReport, 'found' | 'hint'> | null;
}

function step(id: OnboardingStepId, state: OnboardingState, optional = false): OnboardingStep {
  const target: OnboardingTarget = id === 'project' ? 'create' : id === 'login' ? 'login' : id === 'resume' ? 'profile' : 'settings';
  return { id, state, optional, target, note: null };
}

/**
 * 有序清单：创建方向 → 选择模型 → 登录 BOSS → 上传简历 → ChromeDriver（可选）。
 * 没有方向时只看得出第一步（登录态、简历、默认模型都是方向内的资料）；别的方向的登录态视为尚未到达。
 */
export function deriveSteps(input: OnboardingInput): OnboardingStep[] {
  if (input.projectId === null) return [step('project', 'todo')];
  const login = input.loginState;
  const loginState: OnboardingState =
    login === null || login.project_id !== input.projectId ? 'unknown' : login.can_collect ? 'done' : 'todo';
  const driver = input.chromedriver;
  return [
    step('project', 'done'),
    step('model', input.models === null ? 'unknown' : input.models.current !== null ? 'done' : 'todo'),
    step('login', loginState),
    step('resume', input.resumes === null ? 'unknown' : input.resumes.length > 0 ? 'done' : 'todo'),
    {
      ...step('chromedriver', driver == null ? 'unknown' : driver.found && !driver.hint ? 'done' : 'todo', true),
      note: driver?.hint ?? null,
    },
  ];
}

/** 必做步骤是否全部完成（可选步骤不计；资料未到的步骤算未完成）。 */
export function onboardingDone(steps: OnboardingStep[]): boolean {
  return steps.every((item) => item.optional || item.state === 'done');
}

/** 清单是否值得显示：有明确未完成的必做步骤。资料未到的不算——否则每次打开对话页都会先闪一下清单。 */
export function hasPendingWork(steps: OnboardingStep[]): boolean {
  return steps.some((item) => !item.optional && item.state === 'todo');
}

/** 下一步：第一个未完成的必做步骤（对话页突出显示它并带上说明）；全部完成 → null。 */
export function nextStep(steps: OnboardingStep[]): OnboardingStep | null {
  return steps.find((item) => !item.optional && item.state !== 'done') ?? null;
}

/** 还差几步（必做且未完成；资料未到的算在内，取到后自然归位）。 */
export function remainingCount(steps: OnboardingStep[]): number {
  return steps.filter((item) => !item.optional && item.state !== 'done').length;
}

const DISMISS_PREFIX = 'bossagent.onboarding.dismissed.';

/** 「不再提示」在 localStorage 里的键：按方向记，别的方向照常提示。 */
export function onboardingDismissKey(projectId: number): string {
  return `${DISMISS_PREFIX}${projectId}`;
}

export function isOnboardingDismissed(storage: Pick<Storage, 'getItem'> | null | undefined, projectId: number): boolean {
  return storage?.getItem(onboardingDismissKey(projectId)) === '1';
}

export function dismissOnboarding(storage: Pick<Storage, 'setItem'>, projectId: number): void {
  storage.setItem(onboardingDismissKey(projectId), '1');
}
