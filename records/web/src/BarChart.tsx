import { useState } from "react";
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
const PAD = { top: 14, right: 8, bottom: 28, left: 48 };

/** 取一个"整齐"的纵轴上限,刻度落在 1、2、5 的倍数上。 */
export function niceMax(value: number): number {
  if (value <= 0) return 1;
  const exp = Math.pow(10, Math.floor(Math.log10(value)));
  const f = value / exp;
  return (f <= 1 ? 1 : f <= 2 ? 2 : f <= 5 ? 5 : 10) * exp;
}

/** 堆叠柱状图,每天一根。支持悬停/聚焦单日柱体查看明细读数。 */
export function BarChart({ title, unit, days, series, width: W = 720 }: Props) {
  const [activeIdx, setActiveIdx] = useState<number | null>(null);
  const totals = days.map((d) => series.reduce((sum, s) => sum + s.value(d), 0));
  const top = niceMax(Math.max(0, ...totals));
  const plotW = W - PAD.left - PAD.right;
  const plotH = H - PAD.top - PAD.bottom;
  const slot = plotW / Math.max(1, days.length);
  const barW = Math.max(2, slot * 0.68);
  const y = (v: number) => PAD.top + plotH - (v / top) * plotH;
  const ticks = [0, top / 2, top];
  const labelEvery = Math.max(1, Math.ceil(days.length / Math.max(2, Math.floor(W / 90))));
  const sum = totals.reduce((a, b) => a + b, 0);

  const activeDay = activeIdx !== null ? days[activeIdx] : undefined;
  const activeTotal = activeIdx !== null ? (totals[activeIdx] ?? 0) : 0;

  return (
    <figure className="chart" onMouseLeave={() => setActiveIdx(null)}>
      <figcaption>
        <div className="chart-head">
          <span className="chart-title">{title}</span>
          {activeDay ? (
            <span className="chart-readout">
              {shortDate(activeDay.date)} ·{" "}
              {series.length > 1
                ? `${series.map((s) => `${s.label} ${formatCount(s.value(activeDay))}`).join(" · ")}（共 ${formatCount(activeTotal)} ${unit}）`
                : `${formatCount(activeTotal)} ${unit}`}
            </span>
          ) : (
            <span className="chart-readout">合计 {formatCount(sum)} {unit}</span>
          )}
        </div>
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
            <line x1={PAD.left} x2={W - PAD.right} y1={y(t)} y2={y(t)} className={t === 0 ? "grid-base" : "grid"} />
            <text x={PAD.left - 8} y={y(t) + 4} textAnchor="end" className="tick">
              {formatCount(Math.round(t))}
            </text>
          </g>
        ))}
        {days.map((day, i) => {
          const slotX = PAD.left + i * slot;
          const x = slotX + (slot - barW) / 2;
          const isFocused = activeIdx === i;
          const isDimmed = activeIdx !== null && activeIdx !== i;
          let acc = 0;
          return (
            <g
              key={day.date}
              className={`bar-group${isDimmed ? " is-dimmed" : ""}`}
              onMouseEnter={() => setActiveIdx(i)}
              onFocus={() => setActiveIdx(i)}
              onBlur={() => setActiveIdx(null)}
            >
              {isFocused && <rect x={slotX} y={PAD.top} width={slot} height={plotH} rx={4} className="bar-highlight" />}
              <rect x={slotX} y={PAD.top} width={slot} height={plotH} className="bar-hit" />
              {series.map((s) => {
                const v = s.value(day);
                const rect = v > 0 && (
                  <rect
                    x={x}
                    y={y(acc + v)}
                    width={barW}
                    height={Math.max(2, y(acc) - y(acc + v))}
                    rx={Math.min(3, barW / 2)}
                    fill={`var(${s.color})`}
                    className="bar-seg"
                  >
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
