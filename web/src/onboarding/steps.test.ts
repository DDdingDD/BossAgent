// 首启引导清单纯函数的测试（M6，PRD §2.4 场景 0）：步骤推导、完成判定、下一步与「不再提示」的按方向存储。

import { describe, expect, it } from 'vitest';
import type { LoginStateView, ResumeView } from '../types';
import {
  deriveSteps,
  dismissOnboarding,
  hasPendingWork,
  isOnboardingDismissed,
  nextStep,
  onboardingDismissKey,
  onboardingDone,
  remainingCount,
  type OnboardingInput,
  type OnboardingStep,
} from './steps';

const login = (projectId: number, canCollect: boolean): LoginStateView => ({
  project_id: projectId,
  status: canCollect ? 'available' : 'missing',
  account_id: canCollect ? 42 : null,
  account_bound: canCollect,
  cookie_expires_at: null,
  cookie_in_memory: canCollect,
  can_collect: canCollect,
  message: '',
  browser: null,
});

const resume: ResumeView = {
  id: 1,
  project_id: 7,
  version: 1,
  format: 'md',
  file_name: 'a.md',
  file_path: 'resume/a.md',
  text_chars: 10,
  needs_ocr: false,
  revision: 1,
  created_at: '2026-12-07T09:00:00+08:00',
};

const READY: OnboardingInput = {
  projectId: 7,
  models: { current: 'openai/gpt-5' },
  loginState: login(7, true),
  resumes: [resume],
  chromedriver: { found: true },
};

const DRIVER_HINT = 'ChromeDriver 131.0.6778.204 与 Chrome 大版本 130 不一致，请下载 Chrome 130 对应的 Chrome for Testing ChromeDriver';

/** `id → state`（可选步骤带 `*`），便于一眼看出清单形状。 */
const shape = (steps: OnboardingStep[]) => steps.map((item) => `${item.id}${item.optional ? '*' : ''}:${item.state}`).join(' ');

describe('deriveSteps', () => {
  it('only shows the first step before any project exists', () => {
    const steps = deriveSteps({ ...READY, projectId: null });
    expect(shape(steps)).toBe('project:todo');
    expect(steps[0].target).toBe('create');
    expect(onboardingDone(steps)).toBe(false);
  });

  it('derives every step once the required facts are in place', () => {
    const steps = deriveSteps(READY);
    expect(shape(steps)).toBe('project:done model:done login:done resume:done chromedriver*:done');
    expect(steps.map((item) => item.target)).toEqual(['create', 'settings', 'login', 'profile', 'settings']);
    expect(onboardingDone(steps)).toBe(true);
  });

  it('marks a step todo when its fact says so', () => {
    const steps = deriveSteps({ ...READY, models: { current: null }, loginState: login(7, false), resumes: [], chromedriver: { found: false } });
    expect(shape(steps)).toBe('project:done model:todo login:todo resume:todo chromedriver*:todo');
    expect(onboardingDone(steps)).toBe(false);
  });

  it('treats facts that have not arrived as unknown, not as unfinished work', () => {
    const steps = deriveSteps({ projectId: 7, models: null, loginState: null, resumes: null, chromedriver: null });
    expect(shape(steps)).toBe('project:done model:unknown login:unknown resume:unknown chromedriver*:unknown');
    // 资料未到时不能宣布完成；但也没有明确要做的事，清单不显示（免得每次打开对话页先闪一下）
    expect(onboardingDone(steps)).toBe(false);
    expect(hasPendingWork(steps)).toBe(false);
  });

  it('shows the checklist only while a required step is definitely unfinished', () => {
    expect(hasPendingWork(deriveSteps(READY))).toBe(false);
    expect(hasPendingWork(deriveSteps({ ...READY, chromedriver: { found: false } }))).toBe(false);
    expect(hasPendingWork(deriveSteps({ ...READY, models: { current: null } }))).toBe(true);
    expect(hasPendingWork(deriveSteps({ ...READY, projectId: null }))).toBe(true);
  });

  it('ignores a login state that belongs to another project', () => {
    expect(shape(deriveSteps({ ...READY, loginState: login(8, true) }))).toBe('project:done model:done login:unknown resume:done chromedriver*:done');
  });

  it('finishes without the optional chromedriver', () => {
    const steps = deriveSteps({ ...READY, chromedriver: { found: false } });
    expect(shape(steps)).toBe('project:done model:done login:done resume:done chromedriver*:todo');
    expect(onboardingDone(steps)).toBe(true);
  });

  it('does not count a chromedriver that only looks installed', () => {
    // 与环境检测的 all_ok 同一规则：找到了但读不到版本 / 大版本与 Chrome 不一致都带指引，页面通道仍用不了
    const steps = deriveSteps({ ...READY, chromedriver: { found: true, hint: DRIVER_HINT } });
    expect(shape(steps)).toBe('project:done model:done login:done resume:done chromedriver*:todo');
    expect(steps[4].note).toBe(DRIVER_HINT);
    expect(deriveSteps(READY)[4].note).toBeNull();
    // 仍是可选项：不影响完成判定，也不让清单显示
    expect(onboardingDone(steps)).toBe(true);
    expect(hasPendingWork(steps)).toBe(false);
  });
});

describe('nextStep and remainingCount', () => {
  it('points at the first unfinished required step and skips the optional one', () => {
    const steps = deriveSteps({ ...READY, loginState: login(7, false), resumes: [], chromedriver: { found: false } });
    expect(nextStep(steps)?.id).toBe('login');
    expect(remainingCount(steps)).toBe(2);
    expect(nextStep(deriveSteps(READY))).toBeNull();
    expect(remainingCount(deriveSteps(READY))).toBe(0);
  });

  it('counts facts that have not arrived as remaining', () => {
    const steps = deriveSteps({ ...READY, models: null });
    expect(nextStep(steps)?.id).toBe('model');
    expect(remainingCount(steps)).toBe(1);
  });
});

describe('dismissal', () => {
  const memoryStorage = () => {
    const items = new Map<string, string>();
    return {
      getItem: (key: string) => items.get(key) ?? null,
      setItem: (key: string, value: string) => void items.set(key, value),
    };
  };

  it('is stored per project under the documented key', () => {
    expect(onboardingDismissKey(7)).toBe('bossagent.onboarding.dismissed.7');
    const storage = memoryStorage();
    expect(isOnboardingDismissed(storage, 7)).toBe(false);
    expect(isOnboardingDismissed(undefined, 7)).toBe(false);
    dismissOnboarding(storage, 7);
    expect(isOnboardingDismissed(storage, 7)).toBe(true);
    // 别的方向照常提示
    expect(isOnboardingDismissed(storage, 8)).toBe(false);
  });
});
