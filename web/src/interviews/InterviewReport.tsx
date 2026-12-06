// 面试报告视图（M5，PRD §3.8 / AC-08-3 … AC-08-5）：总分 + 雷达图 + 维度表、逐题点评（亮点 / 不足 / 参考要点，证据标注来源）、
// JD 对照、改进建议、简历建议。内容全部来自服务端校验过的 `report`（Agent 生成，Rust 核对库内事实并计算总分），这里只渲染。
// 证据里的 `[P-n]` 可点击切到档案页定位；「待确认」的证据只是 Agent 的判断，没有核实来源。

import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { parseProfileRef } from '../agent/profileRefs';
import { CHIP, SECTION } from '../profile/styles';
import type { InterviewDetail, InterviewEvidence } from '../types';
import { RadarChart } from './RadarChart';
import { dimensionRows, findGroup, hasAnswer, isSkipped, questionTexts, scoreBand, type QuestionGroup } from './report';

const TH = 'px-2 py-1 text-left text-xs font-medium text-ink-3';
const TD = 'px-2 py-1.5 align-top text-sm text-ink';
const BADGE = 'rounded-full px-1.5 py-0 text-[11px]';
const SCORE_TONE = { high: 'text-ok', mid: 'text-warn', low: 'text-bad' } as const;
const GAP_TONE: Record<string, string> = { covered: 'bg-ok-soft text-ok', gap: 'bg-bad-soft text-bad', not_applicable: 'bg-raised text-ink-3' };

/** 无序列表；空列表显示占位文案（报告允许这些数组为空）。 */
function BulletList({ items, empty }: { items: string[]; empty: string }) {
  if (items.length === 0) return <div className="text-sm text-ink-3">{empty}</div>;
  return (
    <ul className="list-disc space-y-0.5 pl-5 text-sm text-ink">
      {items.map((item, index) => (
        <li key={index} className="whitespace-pre-wrap break-words">
          {item}
        </li>
      ))}
    </ul>
  );
}

function Block({ title, children }: { title: string; children: ReactNode }) {
  return (
    <div>
      <div className="text-xs font-medium text-ink-3">{title}</div>
      <div className="mt-1">{children}</div>
    </div>
  );
}

/** 一条不足的证据：回答原文（带引用）/ 档案项 `[P-n]`（可点击定位）/ 待确认。 */
function EvidenceChips({ items, onProfileRef }: { items: InterviewEvidence[]; onProfileRef: (id: number) => void }) {
  const { t } = useTranslation();
  if (items.length === 0) return null;
  return (
    <div className="mt-1 flex flex-wrap items-center gap-1.5">
      {items.map((evidence, index) => {
        const key = `${index}`;
        if (evidence.source === 'answer') {
          return (
            <span key={key} className="flex min-w-0 max-w-full items-center gap-1">
              <span className={`${CHIP} border-accent/60 text-accent`}>{t('interviews.report.evidence.answer')}</span>
              {evidence.quote ? <span className="min-w-0 truncate text-xs text-ink-3" title={evidence.quote}>{`「${evidence.quote}」`}</span> : null}
            </span>
          );
        }
        if (evidence.source === 'profile') {
          const id = evidence.ref === undefined ? null : parseProfileRef(evidence.ref);
          return id === null ? (
            <span key={key} className={`${CHIP} font-mono`}>{evidence.ref || t('interviews.report.evidence.profile')}</span>
          ) : (
            <button key={key} type="button" onClick={() => onProfileRef(id)} className={`${CHIP} border-accent/60 font-mono text-accent hover:border-accent`} title={t('resume.focus.locate')}>
              {evidence.ref}
            </button>
          );
        }
        if (evidence.source === 'to_confirm') {
          return (
            <span key={key} className={`${CHIP} border-warn/50 text-warn`} title={evidence.quote}>
              {t('interviews.report.evidence.to_confirm')}
            </span>
          );
        }
        return (
          <span key={key} className={CHIP}>
            {evidence.source}
          </span>
        );
      })}
    </div>
  );
}

interface InterviewReportProps {
  detail: InterviewDetail;
  /** 详情里的问答记录按题号分组（题干从库里取，报告本身不带题干）。 */
  groups: QuestionGroup[];
  /** 点击 `[P-n]`：切到档案页定位。 */
  onProfileRef: (id: number) => void;
}

export function InterviewReport({ detail, groups, onProfileRef }: InterviewReportProps) {
  const { t } = useTranslation();
  const report = detail.report;
  if (report === null) return null;
  const rows = dimensionRows(detail.plan, report);
  const reportQuestions = [...report.questions].sort((a, b) => a.question_no - b.question_no);

  return (
    <div className="space-y-6">
      <section>
        <h3 className={SECTION}>{t('interviews.report.dimensionsTitle')}</h3>
        <div className="mt-2 flex flex-wrap items-start gap-6">
          <div className="flex shrink-0 flex-col items-center">
            <div className={`text-4xl font-semibold tabular-nums ${SCORE_TONE[scoreBand(report.total_score)]}`}>{report.total_score}</div>
            <div className="mt-0.5 text-xs text-ink-3">{t('interviews.report.total')}</div>
            <RadarChart dimensions={rows} />
          </div>
          <table className="min-w-[20rem] flex-1 border-collapse">
            <thead>
              <tr className="border-b border-border">
                <th className={TH}>{t('interviews.report.columnDimension')}</th>
                <th className={TH}>{t('interviews.report.columnWeight')}</th>
                <th className={TH}>{t('interviews.report.columnScore')}</th>
                <th className={TH}>{t('interviews.report.columnComment')}</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((row) => (
                <tr key={row.key} className="border-b border-border/60 last:border-0">
                  <td className={`${TD} font-medium`}>{row.name}</td>
                  <td className={`${TD} tabular-nums text-ink-2`}>{t('interviews.report.weightValue', { weight: row.weight })}</td>
                  <td className={`${TD} font-mono tabular-nums`}>{t('interviews.report.scoreValue', { score: row.score, max: 5 })}</td>
                  <td className={`${TD} text-ink-2`}>{row.comment || <span className="text-ink-3">—</span>}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </section>

      <section>
        <h3 className={SECTION}>{t('interviews.report.questionsTitle')}</h3>
        {reportQuestions.length === 0 ? <div className="mt-2 text-sm text-ink-3">{t('interviews.report.emptySection')}</div> : null}
        <ol className="mt-2 space-y-3">
          {reportQuestions.map((review) => {
            const group = findGroup(groups, review.question_no);
            return (
              <li key={review.question_no} className="rounded-lg border border-border bg-canvas px-3 py-2.5">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="text-sm font-medium text-ink">{t('interviews.report.questionTitle', { n: review.question_no })}</span>
                  {isSkipped(group) ? <span className={`${BADGE} bg-warn-soft text-warn`}>{t('interviews.page.skipped')}</span> : null}
                  {group !== undefined && !hasAnswer(group) ? <span className="text-xs text-ink-3">{t('interviews.page.noAnswer')}</span> : null}
                </div>
                {questionTexts(group).map((text, index) => (
                  <p key={index} className="mt-1 whitespace-pre-wrap break-words text-sm text-ink-2">
                    {text}
                  </p>
                ))}
                <div className="mt-2 space-y-3">
                  <Block title={t('interviews.report.highlights')}>
                    <BulletList items={review.highlights} empty={t('interviews.report.noHighlights')} />
                  </Block>
                  <Block title={t('interviews.report.weaknesses')}>
                    {review.weaknesses.length === 0 ? (
                      <div className="text-sm text-ink-3">{t('interviews.report.noWeaknesses')}</div>
                    ) : (
                      <ul className="space-y-1.5">
                        {review.weaknesses.map((weakness, index) => (
                          <li key={index}>
                            <div className="whitespace-pre-wrap break-words text-sm text-ink">{weakness.point}</div>
                            <EvidenceChips items={weakness.evidence} onProfileRef={onProfileRef} />
                          </li>
                        ))}
                      </ul>
                    )}
                  </Block>
                  <Block title={t('interviews.report.referencePoints')}>
                    <BulletList items={review.reference_points} empty={t('interviews.report.emptySection')} />
                  </Block>
                </div>
              </li>
            );
          })}
        </ol>
      </section>

      <section>
        <h3 className={SECTION}>{t('interviews.report.jdGapsTitle')}</h3>
        {report.jd_gaps.length === 0 ? <div className="mt-2 text-sm text-ink-3">{t('interviews.report.emptySection')}</div> : null}
        {report.jd_gaps.length > 0 ? (
          <table className="mt-2 w-full border-collapse">
            <thead>
              <tr className="border-b border-border">
                <th className={TH}>{t('interviews.report.columnJd')}</th>
                <th className={TH}>{t('interviews.report.columnStatus')}</th>
                <th className={TH}>{t('interviews.report.columnReason')}</th>
              </tr>
            </thead>
            <tbody>
              {report.jd_gaps.map((gap, index) => (
                <tr key={index} className="border-b border-border/60 last:border-0">
                  <td className={`${TD} text-ink-2`}>{gap.jd_quote}</td>
                  <td className={TD}>
                    <span className={`${BADGE} ${GAP_TONE[gap.status] ?? GAP_TONE.not_applicable}`}>{t(`interviews.report.gapStatus.${gap.status}`, { defaultValue: gap.status })}</span>
                  </td>
                  <td className={`${TD} text-ink-2`}>{gap.reason || <span className="text-ink-3">—</span>}</td>
                </tr>
              ))}
            </tbody>
          </table>
        ) : null}
      </section>

      <section className="grid gap-6 md:grid-cols-2">
        <div>
          <h3 className={SECTION}>{t('interviews.report.improvementsTitle')}</h3>
          <div className="mt-2">
            {report.improvements.length === 0 ? (
              <div className="text-sm text-ink-3">{t('interviews.report.emptySection')}</div>
            ) : (
              <ol className="list-decimal space-y-0.5 pl-5 text-sm text-ink">
                {report.improvements.map((item, index) => (
                  <li key={index} className="whitespace-pre-wrap break-words">
                    {item}
                  </li>
                ))}
              </ol>
            )}
          </div>
        </div>
        <div>
          <h3 className={SECTION}>{t('interviews.report.resumeSuggestionsTitle')}</h3>
          <div className="mt-2">
            <BulletList items={report.resume_suggestions} empty={t('interviews.report.emptySection')} />
          </div>
        </div>
      </section>
    </div>
  );
}
