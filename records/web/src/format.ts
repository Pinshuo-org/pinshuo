import type { Counts } from "./api";

const number = new Intl.NumberFormat("zh-CN");

export const formatCount = (n: number): string => number.format(n);

/** 比例写成百分数;分母为 0 时没有意义,返回 "—"。 */
export function formatRate(part: number, whole: number): string {
  return whole > 0 ? `${((part / whole) * 100).toFixed(1)}%` : "—";
}

/** 毫秒写成秒,保留一位;没有样本时返回 "—"。 */
export function formatSeconds(totalMs: number, samples: number): string {
  return samples > 0 ? `${(totalMs / samples / 1000).toFixed(1)} 秒` : "—";
}

/** `2026-12-17` → `12-17`,图上的刻度用。 */
export const shortDate = (date: string): string => date.slice(5);

/** Unix 毫秒 → 本地时间的 `YYYY-MM-DD HH:mm`。 */
export function formatTime(ms: number): string {
  const d = new Date(ms);
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

/** 这一天有没有任何记录(含被撤销的)。 */
export function isActive(c: Counts): boolean {
  return c.pinyin.decisions + c.pinyin.undone + c.speech.decisions > 0;
}
