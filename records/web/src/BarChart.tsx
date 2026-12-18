import type { Day } from "./api";
import { formatCount, shortDate } from "./format";

export interface Series {
  key: string;
  label: string;
  /** CSS 变量名,颜色在 styles.css 里按明暗主题定义。 */
  color: string;
  value: (day: Day) => number;
}

interface Props {
  title: string;
  unit: string;
  days: Day[];
  series: Series[];
  /** 画布宽度(viewBox 单位)。并排的两张半宽图用 360,字号才不会被缩得太小。 */
  width?: number;
}

const H = 220;
const PAD = { top: 12, right: 8, bottom: 28, left: 48 };

/** 取一个"整齐"的纵轴上限,刻度落在 1、2、5 的倍数上。 */
export function niceMax(value: number): number {
  if (value <= 0) return 1;
  const exp = Math.pow(10, Math.floor(Math.log10(value)));
  const f = value / exp;
  return (f <= 1 ? 1 : f <= 2 ? 2 : f <= 5 ? 5 : 10) * exp;
}

/** 堆叠柱状图,每天一根。图下方的表格给精确数字,这里只管形状,所以用 role="img" 加一句摘要。 */
export function BarChart({ title, unit, days, series, width: W = 720 }: Props) {
  const totals = days.map((d) => series.reduce((sum, s) => sum + s.value(d), 0));
  const top = niceMax(Math.max(0, ...totals));
  const plotW = W - PAD.left - PAD.right;
  const plotH = H - PAD.top - PAD.bottom;
  const slot = plotW / Math.max(1, days.length);
  const barW = Math.max(1, slot * 0.7);
  const y = (v: number) => PAD.top + plotH - (v / top) * plotH;
  const ticks = [0, top / 2, top];
  const labelEvery = Math.max(1, Math.ceil(days.length / Math.max(2, Math.floor(W / 90))));
  const sum = totals.reduce((a, b) => a + b, 0);

  return (
    <figure className="chart">
      <figcaption>
        <span className="chart-title">{title}</span>
        <span className="legend">
          {series.map((s) => (
            <span key={s.key} className="legend-item">
              <i className="swatch" style={{ background: `var(${s.color})` }} aria-hidden="true" />
              {s.label}
            </span>
          ))}
        </span>
      </figcaption>
      <svg viewBox={`0 0 ${W} ${H}`} role="img" aria-label={`${title},共 ${days.length} 天,合计 ${formatCount(sum)} ${unit}`}>
        {ticks.map((t) => (
          <g key={t}>
            <line x1={PAD.left} x2={W - PAD.right} y1={y(t)} y2={y(t)} className="grid" />
            <text x={PAD.left - 6} y={y(t) + 4} textAnchor="end" className="tick">
              {formatCount(Math.round(t))}
            </text>
          </g>
        ))}
        {days.map((day, i) => {
          const x = PAD.left + i * slot + (slot - barW) / 2;
          let acc = 0;
          return (
            <g key={day.date}>
              {series.map((s) => {
                const v = s.value(day);
                const rect = v > 0 && (
                  <rect x={x} y={y(acc + v)} width={barW} height={Math.max(1, y(acc) - y(acc + v))} fill={`var(${s.color})`}>
                    <title>{`${day.date} ${s.label} ${formatCount(v)} ${unit}`}</title>
                  </rect>
                );
                acc += v;
                return rect ? <g key={s.key}>{rect}</g> : null;
              })}
              {i % labelEvery === 0 && (
                <text x={x + barW / 2} y={H - 8} textAnchor="middle" className="tick">
                  {shortDate(day.date)}
                </text>
              )}
            </g>
          );
        })}
      </svg>
    </figure>
  );
}
