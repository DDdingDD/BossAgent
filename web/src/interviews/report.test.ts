import { describe, expect, it } from 'vitest';
import type { InterviewMessage, InterviewPlanView, InterviewReport } from '../types';
import { RADAR_RINGS, dimensionRows, findGroup, groupMessages, hasAnswer, isSkipped, questionTexts, radarGeometry, radarLabel, scoreBand, svgPoints } from './report';

function message(id: number, question_no: number, kind: string, role = kind === 'answer' ? 'candidate' : 'interviewer', content = ''): InterviewMessage {
  return { id, role, kind, question_no, content: content || `${kind}-${id}`, created_at: '2026-12-06T10:00:00Z' };
}

describe('groupMessages', () => {
  it('groups by question number ascending and keeps the recorded order inside a group', () => {
    const groups = groupMessages([
      message(1, 0, 'summary'),
      message(2, 1, 'question'),
      message(3, 1, 'answer'),
      message(4, 2, 'question'),
      // 追问晚于第 2 题的提出，但属于第 1 题：留在第 1 组、排在回答之后
      message(5, 1, 'followup'),
    ]);
    expect(groups.map((group) => group.question_no)).toEqual([0, 1, 2]);
    expect(groups[1].messages.map((m) => m.id)).toEqual([2, 3, 5]);
    expect(groups[0].messages[0].content).toBe('summary-1');
    expect(groupMessages([])).toEqual([]);
  });
});

describe('question helpers', () => {
  const groups = groupMessages([message(1, 1, 'question', 'interviewer', 'Q'), message(2, 1, 'followup', 'interviewer', 'F'), message(3, 1, 'skip', 'system'), message(4, 2, 'question')]);

  it('takes the question and follow-up texts as the prompt of a question', () => {
    expect(questionTexts(findGroup(groups, 1))).toEqual(['Q', 'F']);
    expect(questionTexts(findGroup(groups, 9))).toEqual([]);
  });

  it('detects answers and skips, also for unknown questions', () => {
    expect(hasAnswer(findGroup(groups, 1))).toBe(false);
    expect(hasAnswer(findGroup(groups, 2))).toBe(false);
    expect(isSkipped(findGroup(groups, 1))).toBe(true);
    expect(isSkipped(findGroup(groups, 2))).toBe(false);
    expect(hasAnswer(undefined)).toBe(false);
    expect(isSkipped(undefined)).toBe(false);
  });
});

describe('dimensionRows', () => {
  const plan: InterviewPlanView = {
    based_on_resume: true,
    dimensions: [
      { key: 'rust', name: 'Rust 基础', weight: 30 },
      { key: 'system', name: '系统设计', weight: 70 },
    ],
  };
  const report: InterviewReport = {
    total_score: 76,
    file_path: null,
    dimensions: [
      { key: 'rust', score: 4, comment: '扎实' },
      { key: 'other', score: 2, comment: '多余' },
    ],
    questions: [],
    jd_gaps: [],
    improvements: [],
    resume_suggestions: [],
  };

  it('merges plan weights with report scores in plan order and tolerates a missing score', () => {
    expect(dimensionRows(plan, report)).toEqual([
      { key: 'rust', name: 'Rust 基础', weight: 30, score: 4, comment: '扎实' },
      { key: 'system', name: '系统设计', weight: 70, score: 0, comment: '' },
    ]);
  });
});

describe('radarGeometry', () => {
  const close = (point: { x: number; y: number }, x: number, y: number) => {
    expect(point.x).toBeCloseTo(x, 6);
    expect(point.y).toBeCloseTo(y, 6);
  };

  it('puts the first axis on top and spreads the rest clockwise', () => {
    const geometry = radarGeometry([3, 3, 3, 3], 200);
    close(geometry.center, 100, 100);
    expect(geometry.radius).toBe(52);
    close(geometry.axes[0], 0, -1);
    close(geometry.axes[1], 1, 0);
    close(geometry.axes[2], 0, 1);
    close(geometry.axes[3], -1, 0);
    // 第 0 轴在正上方 → 文本居中；右侧左对齐、左侧右对齐
    expect(geometry.labels.map((label) => label.anchor)).toEqual(['middle', 'start', 'middle', 'end']);
  });

  it('scales each vertex by its score between the centre and the outer ring', () => {
    const geometry = radarGeometry([5, 1, 0, 3], 200);
    expect(geometry.polygon).toHaveLength(4);
    close(geometry.polygon[0], 100, 48);
    close(geometry.polygon[1], 100 + 52 / 5, 100);
    // 0 分落在中心
    close(geometry.polygon[2], 100, 100);
    close(geometry.polygon[3], 100 - (52 * 3) / 5, 100);
  });

  it('draws five rings from the centre outwards, the outer one matching full marks', () => {
    const geometry = radarGeometry([3, 3, 3, 3, 3], 200);
    expect(geometry.rings).toHaveLength(RADAR_RINGS);
    const full = radarGeometry([5, 5, 5, 5, 5], 200);
    expect(geometry.rings[4]).toEqual(full.polygon);
    // 每一环是外环的等比缩小
    geometry.rings.forEach((ring, index) => {
      const ratio = (index + 1) / RADAR_RINGS;
      ring.forEach((point, vertex) => close(point, 100 + (full.polygon[vertex].x - 100) * ratio, 100 + (full.polygon[vertex].y - 100) * ratio));
    });
  });

  it('clamps out-of-range and non-finite scores and refuses fewer than three axes', () => {
    const clamped = radarGeometry([9, -3, Number.NaN, 2.5], 200);
    close(clamped.polygon[0], 100, 48);
    close(clamped.polygon[1], 100, 100);
    close(clamped.polygon[2], 100, 100);
    close(clamped.polygon[3], 100 - (52 * 2.5) / 5, 100);
    const few = radarGeometry([4, 4], 200);
    expect(few.axes).toEqual([]);
    expect(few.rings).toEqual([]);
    expect(few.polygon).toEqual([]);
    expect(few.labels).toEqual([]);
  });

  it('formats SVG point lists with one decimal', () => {
    expect(svgPoints([{ x: 100, y: 48 }, { x: 100.04, y: 151.96 }])).toBe('100.0,48.0 100.0,152.0');
  });
});

describe('radarLabel / scoreBand', () => {
  it('appends the score and truncates long names', () => {
    expect(radarLabel('Rust 基础', 4)).toBe('Rust 基础 4');
    expect(radarLabel('  系统设计  ', 3)).toBe('系统设计 3');
    // 前 10 个字符 + 省略号
    expect(radarLabel('分布式系统与高并发架构设计', 2)).toBe('分布式系统与高并发架… 2');
  });

  it('bands the total score for colouring only', () => {
    expect(scoreBand(80)).toBe('high');
    expect(scoreBand(79)).toBe('mid');
    expect(scoreBand(60)).toBe('mid');
    expect(scoreBand(59)).toBe('low');
    expect(scoreBand(Number.NaN)).toBe('low');
  });
});
