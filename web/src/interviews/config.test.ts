import { describe, expect, it } from 'vitest';
import type { TranslateFn } from '../agent/ready';
import {
  DEFAULT_INTERVIEW_CONFIG,
  INTERVIEW_DIFFICULTIES,
  INTERVIEW_MODES,
  MOCK_INTERVIEW_PROMPT,
  QUESTION_TARGETS,
  interviewDifficultyLabel,
  interviewModeLabel,
  interviewStatusLabel,
  mockInterviewPrompt,
} from './config';

/** 测试用翻译：只认字典里的键，按 i18next 的插值语法替换；缺键时返回 defaultValue（没有则返回键名）。 */
const zh: Record<string, string> = {
  'interviews.mode.technical': '技术面',
  'interviews.mode.comprehensive': '综合面',
  'interviews.difficulty.auto': '难度自适应',
  'interviews.status.completed': '已完成',
  'interviews.config.prompt': '/skill:mock-interview 岗位 #{{id}}：{{mode}} · {{difficulty}} · {{target}} 题 · {{resume}}',
  'interviews.config.promptResume': '基于简历追问',
  'interviews.config.promptNoResume': '不按简历问',
};
const t: TranslateFn = (key, options = {}) => {
  const template = zh[key];
  if (template === undefined) return 'defaultValue' in options ? String(options.defaultValue) : key;
  return template.replace(/{{\s*(\w+)\s*}}/g, (_match, name: string) => String(options[name] ?? ''));
};

describe('interview config constants', () => {
  it('mirrors the Rust plan constants and the skill default', () => {
    expect(INTERVIEW_MODES).toEqual(['technical', 'comprehensive', 'behavioral', 'hr', 'project_deep_dive']);
    expect(INTERVIEW_DIFFICULTIES).toEqual(['auto', 'basic', 'advanced', 'pressure']);
    expect(QUESTION_TARGETS).toEqual([6, 8, 10]);
    // 技能默认：技术面 · 难度自适应 · 8 题 · 基于简历追问
    expect(DEFAULT_INTERVIEW_CONFIG).toEqual({ mode: 'technical', difficulty: 'auto', target: 8, basedOnResume: true });
    expect(MOCK_INTERVIEW_PROMPT).toBe('/skill:mock-interview');
  });

  it('labels known values and falls back to the raw value', () => {
    expect(interviewModeLabel('technical', t)).toBe('技术面');
    expect(interviewDifficultyLabel('auto', t)).toBe('难度自适应');
    expect(interviewStatusLabel('completed', t)).toBe('已完成');
    expect(interviewModeLabel('weird', t)).toBe('weird');
    expect(interviewDifficultyLabel('pressure', t)).toBe('pressure');
  });
});

describe('mockInterviewPrompt', () => {
  it('spells the job, the localized mode, the literal difficulty code, the target and the resume choice', () => {
    expect(mockInterviewPrompt(12, DEFAULT_INTERVIEW_CONFIG, t)).toBe('/skill:mock-interview 岗位 #12：技术面 · auto · 8 题 · 基于简历追问');
  });

  it('keeps the difficulty code literal for every option so the skill reads it directly', () => {
    for (const difficulty of INTERVIEW_DIFFICULTIES) {
      expect(mockInterviewPrompt(3, { ...DEFAULT_INTERVIEW_CONFIG, difficulty }, t)).toContain(` · ${difficulty} · `);
    }
  });

  it('switches to the no-resume wording and uses the localized mode word', () => {
    expect(mockInterviewPrompt(3, { mode: 'comprehensive', difficulty: 'basic', target: 10, basedOnResume: false }, t)).toBe(
      '/skill:mock-interview 岗位 #3：综合面 · basic · 10 题 · 不按简历问',
    );
  });
});
