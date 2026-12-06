// 维度评分雷达图（M5，PRD §3.8 / AC-08-3）：内联 SVG，不引图表库。正 n 边形网格（5 环）+ 单一系列的评分多边形，
// 顶点直接标「维度名 评分」；颜色全部走主题变量，深浅色自动跟随。维度少于 3 个不成图（维度表仍完整）。

import { useTranslation } from 'react-i18next';
import { RADAR_MAX_SCORE, RADAR_MIN_AXES, radarGeometry, radarLabel, svgPoints } from './report';

interface RadarChartProps {
  /** 方案顺序的维度（名称 + 1–5 评分）。 */
  dimensions: { name: string; score: number }[];
  size?: number;
}

export function RadarChart({ dimensions, size = 260 }: RadarChartProps) {
  const { t } = useTranslation();
  const geometry = radarGeometry(
    dimensions.map((dimension) => dimension.score),
    size,
  );
  if (geometry.axes.length < RADAR_MIN_AXES) return null;
  // 无障碍摘要与悬停提示：读屏软件与复制出的文本都能拿到每个维度的评分
  const summary = t('interviews.report.radarLabel', {
    items: dimensions.map((dimension) => t('interviews.report.radarItem', { name: dimension.name, score: dimension.score })).join(t('interviews.report.radarSeparator')),
  });
  const { center, radius } = geometry;

  return (
    <svg viewBox={`0 0 ${size} ${size}`} width={size} height={size} role="img" aria-label={summary} className="shrink-0">
      <title>{summary}</title>
      {geometry.rings.map((ring, index) => (
        <polygon key={index} points={svgPoints(ring)} fill="none" stroke="var(--color-border)" strokeWidth={1} />
      ))}
      {geometry.axes.map((dir, index) => (
        <line key={index} x1={center.x} y1={center.y} x2={center.x + dir.x * radius} y2={center.y + dir.y * radius} stroke="var(--color-border)" strokeWidth={1} />
      ))}
      <polygon points={svgPoints(geometry.polygon)} fill="var(--color-accent)" fillOpacity={0.18} stroke="var(--color-accent)" strokeWidth={2} strokeLinejoin="round" />
      {geometry.polygon.map((point, index) => (
        <circle key={index} cx={point.x} cy={point.y} r={3} fill="var(--color-panel)" stroke="var(--color-accent)" strokeWidth={1.5} />
      ))}
      {dimensions.map((dimension, index) => {
        const label = geometry.labels[index];
        return (
          <text key={index} x={label.point.x} y={label.point.y} textAnchor={label.anchor} dominantBaseline="middle" fontSize={11} fill="var(--color-ink-2)" className="select-none">
            <title>{`${dimension.name} ${dimension.score} / ${RADAR_MAX_SCORE}`}</title>
            {radarLabel(dimension.name, dimension.score)}
          </text>
        );
      })}
    </svg>
  );
}
