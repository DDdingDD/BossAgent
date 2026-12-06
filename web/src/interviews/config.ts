// 模拟面试配置（M5，PRD §3.8）：岗位抽屉「模拟面试」弹窗的选项与预填给 Agent 的提示词。
// 提示词只预填到对话输入框（不自动发送），岗位由固定条带出（chat/pinned.ts）；
// 技能按消息里的「模式 / 难度 / 题量 / 是否基于简历」取配置（resources/skills/mock-interview/SKILL.md）。
// 取值与 Rust 的 interviews::plan 同一组常量（mode / difficulty / question_target）。Vitest 在 node 环境直接测试。

import type { TranslateFn } from '../agent/ready';

export const INTERVIEW_MODES = ['technical', 'comprehensive', 'behavioral', 'hr', 'project_deep_dive'] as const;
export type InterviewModeOption = (typeof INTERVIEW_MODES)[number];

export const INTERVIEW_DIFFICULTIES = ['auto', 'basic', 'advanced', 'pressure'] as const;
export type InterviewDifficultyOption = (typeof INTERVIEW_DIFFICULTIES)[number];

export const QUESTION_TARGETS = [6, 8, 10] as const;
export type QuestionTarget = (typeof QUESTION_TARGETS)[number];

export interface InterviewConfig {
  mode: InterviewModeOption;
  difficulty: InterviewDifficultyOption;
  target: QuestionTarget;
  basedOnResume: boolean;
}

/** 技能的默认配置：技术面 · 难度自适应 · 8 题 · 基于简历追问。 */
export const DEFAULT_INTERVIEW_CONFIG: InterviewConfig = { mode: 'technical', difficulty: 'auto', target: 8, basedOnResume: true };

/** 技能命令（Pi 1.6 的 `/skill:` 展开等价于发送 SKILL.md 正文；技能正文也已由扩展内联进系统提示）。 */
export const MOCK_INTERVIEW_PROMPT = '/skill:mock-interview';

export function interviewModeLabel(mode: string, t: TranslateFn): string {
  return t(`interviews.mode.${mode}`, { defaultValue: mode });
}

export function interviewDifficultyLabel(difficulty: string, t: TranslateFn): string {
  return t(`interviews.difficulty.${difficulty}`, { defaultValue: difficulty });
}

export function interviewStatusLabel(status: string, t: TranslateFn): string {
  return t(`interviews.status.${status}`, { defaultValue: status });
}

/**
 * 预填到输入框的消息：命令 + 岗位 #id + 配置。模式用本地化词（技能的口语映射表能识别中英文），
 * 难度保持字面码（auto / basic / advanced / pressure，技能直接取值），题量与「是否基于简历」按技能的读法写。
 * 岗位同时出现在正文里：用户发送前取消固定时技能仍知道面的是哪个岗位。
 */
export function mockInterviewPrompt(jobId: number, config: InterviewConfig, t: TranslateFn): string {
  return t('interviews.config.prompt', {
    id: jobId,
    mode: interviewModeLabel(config.mode, t),
    difficulty: config.difficulty,
    target: config.target,
    resume: t(config.basedOnResume ? 'interviews.config.promptResume' : 'interviews.config.promptNoResume'),
  });
}
