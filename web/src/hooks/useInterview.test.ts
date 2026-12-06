import { describe, expect, it } from 'vitest';
import type { InterviewSummary } from '../types';
import { pickCurrentInterview } from './useInterview';
import type { InterviewUpdated } from './useAgentStream';

function summary(id: number, status: InterviewSummary['status'], sessionId = 's1', seq = 1): InterviewUpdated {
  return {
    seq,
    summary: {
      id,
      project_id: 1,
      job_id: 10,
      job: { id: 10, title: '后端', company: '某公司', city: '上海', salary_text: '' },
      mode: 'technical',
      difficulty: 'auto',
      question_target: 8,
      status,
      pi_session_id: sessionId,
      asked: 3,
      answered: 2,
      hint_count: 0,
      skip_count: 0,
      total_score: status === 'completed' ? 76 : null,
      started_at: '2026-12-06T10:00:00Z',
      ended_at: null,
    },
  };
}

describe('pickCurrentInterview', () => {
  it('only considers the current Pi session', () => {
    const events = { 1: summary(1, 'active', 's-old', 50), 2: summary(2, 'active', 's1', 40) };
    expect(pickCurrentInterview(events, 's1', 0)?.summary.id).toBe(2);
    expect(pickCurrentInterview(events, 's-other', 0)).toBeNull();
  });

  it('prefers events newer than the hydration snapshot, latest first', () => {
    const events = { 2: summary(2, 'active', 's1', 40), 3: summary(2, 'completed', 's1', 45), 4: summary(2, 'active', 's1', 43) };
    expect(pickCurrentInterview(events, 's1', 41)?.seq).toBe(45);
  });

  it('lets hydration supersede older active events but keeps older terminal ones', () => {
    // 水合（seq 50）之后没有新事件：早先的 active 可能已被覆盖，交给水合判断
    expect(pickCurrentInterview({ 1: summary(1, 'active', 's1', 40) }, 's1', 50)).toBeNull();
    // 「报告已生成」要留到用户关闭（例如离开对话页再回来）
    expect(pickCurrentInterview({ 1: summary(1, 'completed', 's1', 40) }, 's1', 50)?.summary.status).toBe('completed');
    // 中止的不值得显示
    expect(pickCurrentInterview({ 1: summary(1, 'aborted', 's1', 40) }, 's1', 50)).toBeNull();
  });

  it('treats everything as new before any hydration and picks the newest terminal one among older events', () => {
    expect(pickCurrentInterview({ 1: summary(1, 'active', 's1', 40) }, 's1', 0)?.summary.status).toBe('active');
    const older = { 1: summary(1, 'completed', 's1', 30), 2: summary(2, 'completed', 's1', 35) };
    expect(pickCurrentInterview(older, 's1', 50)?.summary.id).toBe(2);
  });
});
