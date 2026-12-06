// 「开始模拟面试」配置弹窗（M5，PRD §3.8）：模式 / 难度 / 题量 / 是否基于简历追问 → 预填 mock-interview 命令到对话输入框。
// 「去对话页开始」只把岗位固定到对话并预填消息（发送前可修改）；面试方案由 Agent 读取 JD 与档案后给出，
// 创建面试走 MCP 两段确认（对话页的确认卡片），这里不直接创建任何东西。

import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { jobLabel } from '../chat/pinned';
import { Modal } from '../components/Modal';
import type { JobBrief } from '../types';
import { DEFAULT_INTERVIEW_CONFIG, INTERVIEW_DIFFICULTIES, INTERVIEW_MODES, MOCK_INTERVIEW_PROMPT, QUESTION_TARGETS, interviewDifficultyLabel, interviewModeLabel, mockInterviewPrompt, type InterviewConfig } from './config';

interface InterviewConfigModalProps {
  job: JobBrief;
  onClose: () => void;
  /** 「去对话页开始」：把岗位固定到对话并预填这条消息（岗位引用行由对话页发送时追加）。 */
  onStart: (draft: string) => void;
}

const LABEL = 'block text-sm font-medium text-ink-2';
const HINT = 'mt-1 block text-xs text-ink-3';
const SELECT = 'mt-1 w-full rounded-md border border-border bg-canvas px-2 py-1.5 text-sm text-ink';
const BUTTON = 'inline-flex items-center gap-1 rounded-md border border-border bg-raised px-3 py-1.5 text-sm text-ink-2 hover:bg-hover hover:text-ink disabled:cursor-default disabled:opacity-50';
const PRIMARY = 'inline-flex items-center gap-1 rounded-md bg-accent px-3 py-1.5 text-sm font-medium text-white hover:bg-accent-hover disabled:cursor-default disabled:opacity-50';

export function InterviewConfigModal({ job, onClose, onStart }: InterviewConfigModalProps) {
  const { t } = useTranslation();
  const [config, setConfig] = useState<InterviewConfig>(DEFAULT_INTERVIEW_CONFIG);
  const translate = (key: string, options?: Record<string, unknown>) => t(key, options);
  const draft = mockInterviewPrompt(job.id, config, translate);

  return (
    <Modal
      title={t('interviews.config.title')}
      onClose={onClose}
      footer={
        <div className="flex justify-end gap-2">
          <button type="button" onClick={onClose} className={BUTTON}>
            {t('common.cancel')}
          </button>
          <button type="button" onClick={() => onStart(draft)} className={PRIMARY}>
            {t('interviews.config.start')}
          </button>
        </div>
      }
    >
      <div className="space-y-4">
        <div>
          <div className={LABEL}>{t('interviews.config.job')}</div>
          <div className="mt-1 text-sm text-ink">{jobLabel(job)}</div>
        </div>
        <div className="grid grid-cols-3 gap-3">
          <label>
            <span className={LABEL}>{t('interviews.config.mode')}</span>
            <select value={config.mode} onChange={(event) => setConfig((prev) => ({ ...prev, mode: event.target.value as InterviewConfig['mode'] }))} className={SELECT}>
              {INTERVIEW_MODES.map((mode) => (
                <option key={mode} value={mode}>
                  {interviewModeLabel(mode, translate)}
                </option>
              ))}
            </select>
          </label>
          <label>
            <span className={LABEL}>{t('interviews.config.difficulty')}</span>
            <select value={config.difficulty} onChange={(event) => setConfig((prev) => ({ ...prev, difficulty: event.target.value as InterviewConfig['difficulty'] }))} className={SELECT}>
              {INTERVIEW_DIFFICULTIES.map((difficulty) => (
                <option key={difficulty} value={difficulty}>
                  {interviewDifficultyLabel(difficulty, translate)}
                </option>
              ))}
            </select>
          </label>
          <label>
            <span className={LABEL}>{t('interviews.config.target')}</span>
            <select value={config.target} onChange={(event) => setConfig((prev) => ({ ...prev, target: Number(event.target.value) as InterviewConfig['target'] }))} className={SELECT}>
              {QUESTION_TARGETS.map((target) => (
                <option key={target} value={target}>
                  {t('interviews.config.targetOption', { n: target })}
                </option>
              ))}
            </select>
          </label>
        </div>
        <label className="flex items-start gap-2">
          <input type="checkbox" checked={config.basedOnResume} onChange={(event) => setConfig((prev) => ({ ...prev, basedOnResume: event.target.checked }))} className="mt-0.5" />
          <span>
            <span className="block text-sm text-ink">{t('interviews.config.basedOnResume')}</span>
            <span className={HINT}>{t('interviews.config.basedOnResumeHint')}</span>
          </span>
        </label>
        <div>
          <div className={LABEL}>{t('interviews.config.promptPreview')}</div>
          <pre className="mt-1 whitespace-pre-wrap break-words rounded-md border border-border bg-canvas px-3 py-2 font-sans text-sm text-ink-2">{draft}</pre>
          <p className={HINT}>{t('interviews.config.hint', { command: MOCK_INTERVIEW_PROMPT })}</p>
        </div>
      </div>
    </Modal>
  );
}
