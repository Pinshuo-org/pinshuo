import { useRef, useState, type CSSProperties, type KeyboardEvent, type MouseEvent, type ReactNode } from "react";
import {
  Activity,
  ArrowRight,
  CircleCheck,
  Clock,
  Gauge,
  Lightbulb,
  Mic,
  Minus,
  Sparkles,
  TrendingDown,
  TrendingUp,
  TriangleAlert,
} from "lucide-react";
import {
  loadHourly,
  loadQuality,
  loadSpeechReport,
  type Day,
  type Hourly,
  type PinyinQuality,
  type Snapshot,
  type SpeechReport,
  type Status,
} from "./api";
import { niceMax } from "./BarChart";
import { formatAgo, formatCount, formatRate, formatSeconds, formatTime, isActive, shortDate } from "./format";
import { LOCALES, useI18n } from "./i18n";
import { candidateUndoRate, cardsAvoided, isStale, lostUtterances, MIN_HUMAN_CARDS, qualityHints, recommendEngine, speechUndoRate } from "./insights";
import { useReport, type Load } from "./Reports";
import type { Navigate } from "./useHashRoute";
import { Skeleton } from "@/components/ui/skeleton";
import "./overview.css";

type Tone = "cobalt" | "mint" | "tangerine" | "indigo" | "amber";

const pct = (value: number | null): string => (value === null ? "—" : `${(value * 100).toFixed(1)}%`);
const seconds = (ms: number): string => `${(ms / 1000).toFixed(1)} s`;

/**
 * The overview: one summary per question the records center answers (how much, how well, which engine, when, is the data whole).
 * Each summary links to the page that answers it in full; a click on the panel itself does the same, and the browser morphs
 * the panel into that page where it can (see `navigate` in useHashRoute.ts).
 */
export function Overview({ data, navigate }: { data: Snapshot; navigate: Navigate }) {
  const { t } = useI18n();
  const { summary, status } = data;
  return (
    <section className="overview" aria-label={t("overview.aria")}>
      <div className="overview-grid">
        <TodayPanel data={data} navigate={navigate} />
        <QualityPanel days={summary.days} decisions={status.decisions} navigate={navigate} />
        <SpeechPanel data={data} navigate={navigate} />
        <RhythmPanel days={summary.days} decisions={status.decisions} navigate={navigate} />
        <HealthPanel status={status} navigate={navigate} />
      </div>
    </section>
  );
}

// ---- Panel frame ----

function Panel(props: {
  id: string;
  tone: Tone;
  icon: ReactNode;
  title: string;
  href: string;
  navigate: Navigate;
  className?: string;
  children: ReactNode;
}) {
  const { t } = useI18n();
  const ref = useRef<HTMLElement>(null);
  const open = (event: MouseEvent) => {
    // Modified clicks keep their usual meaning (new tab, new window) on the link.
    if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    props.navigate(props.href, ref.current);
  };
  // The panel as a whole is a large click target for the mouse; the link in the header is the one for the keyboard and for assistive technology.
  const onPanelClick = (event: MouseEvent) => {
    if ((event.target as HTMLElement).closest("a, button, [data-no-nav]")) return;
    open(event);
  };
  return (
    <section
      ref={ref}
      className={`panel tone-${props.tone}${props.className ? ` ${props.className}` : ""}`}
      aria-labelledby={`panel-${props.id}`}
      data-href={props.href}
      onClick={onPanelClick}
    >
      <header className="panel-head">
        <h2 id={`panel-${props.id}`}>
          <span className="panel-icon" aria-hidden="true">
            {props.icon}
          </span>
          {props.title}
        </h2>
        <a className="panel-link" href={props.href} onClick={open}>
          {t("overview.details")}
          <span className="sr-only"> · {props.title}</span>
          <ArrowRight aria-hidden="true" />
        </a>
      </header>
      {props.children}
    </section>
  );
}

/** The body of a panel that loads its own report: a skeleton while it loads, the reason when it fails. */
function Loaded<T>({ load, children }: { load: Load<T>; children: (data: T) => ReactNode }) {
  const { t } = useI18n();
  if (load.state === "loading") {
    return (
      <div className="panel-skeleton" role="status" aria-label={t("report.loading")}>
        <Skeleton className="h-9 w-28" />
        <Skeleton className="h-3 w-full" />
        <Skeleton className="h-3 w-4/5" />
      </div>
    );
  }
  if (load.state === "error") {
    return (
      <p role="alert" className="panel-error">
        <TriangleAlert aria-hidden="true" />
        <span>{t("overview.error", { message: load.message })}</span>
      </p>
    );
  }
  return <>{children(load.data)}</>;
}

// ---- Today ----

type DeltaKind = "up" | "down" | "flat" | "none";

/** Today against the average of the earlier days that had any input; `null` when there is nothing fair to compare with. */
export function dailyDelta(days: Day[]): { kind: DeltaKind; pct: number } {
  const today = days[days.length - 1];
  if (!today || !isActive(today)) return { kind: "none", pct: 0 };
  const earlier = days.slice(0, -1).filter(isActive);
  const avg = earlier.length > 0 ? earlier.reduce((n, d) => n + d.output_chars, 0) / earlier.length : 0;
  if (avg <= 0) return { kind: "none", pct: 0 };
  const change = (today.output_chars - avg) / avg;
  if (Math.abs(change) < 0.05) return { kind: "flat", pct: 0 };
  return { kind: change > 0 ? "up" : "down", pct: Math.round(Math.abs(change) * 100) };
}

function TodayPanel({ data, navigate }: { data: Snapshot; navigate: Navigate }) {
  const { t } = useI18n();
  const { days, summary } = data;
  const today = days[days.length - 1];
  const totals = summary.totals;
  const delta = dailyDelta(days);
  const avgOutput = summary.active_days > 0 ? Math.round(totals.output_chars / summary.active_days) : 0;
  const idle = !today || !isActive(today);
  const DeltaIcon = delta.kind === "up" ? TrendingUp : delta.kind === "down" ? TrendingDown : Minus;
  const deltaText =
    delta.kind === "up"
      ? t("overview.delta.up", { pct: `${delta.pct}%` })
      : delta.kind === "down"
        ? t("overview.delta.down", { pct: `${delta.pct}%` })
        : delta.kind === "flat"
          ? t("overview.delta.flat")
          : idle
            ? t("overview.delta.idle")
            : t("overview.delta.none");
  return (
    <Panel id="today" tone="cobalt" icon={<Sparkles />} title={t("tile.todayOutput")} href="#/stats/output" navigate={navigate} className="panel--hero">
      <div className="hero">
        <div className="hero-figure">
          <p className="figure">
            <span className="figure-value figure-value--lg">{formatCount(today?.output_chars ?? 0)}</span>
            <span className="unit">{t("unit.chars")}</span>
          </p>
          <p className={`delta delta--${delta.kind}`}>
            <DeltaIcon aria-hidden="true" />
            {deltaText}
          </p>
          <p className="muted">{t("note.pinyinSpeech", { pinyin: formatCount(today?.pinyin.chars ?? 0), speech: formatCount(today?.speech.chars ?? 0) })}</p>
          <dl className="facts">
            <Fact label={t("tile.todayInput")} value={`${formatCount(today?.input_letters ?? 0)} ${t("unit.letters")}`} note={t("note.speechSegments", { n: formatCount(today?.speech_segments ?? 0) })} />
            <Fact
              label={t("tile.periodOutput", { n: summary.days })}
              value={`${formatCount(totals.output_chars)} ${t("unit.chars")}`}
              note={t("note.activeDays", { active: summary.active_days, avg: formatCount(avgOutput) })}
            />
            <Fact
              label={t("tile.periodInput", { n: summary.days })}
              value={`${formatCount(totals.input_letters)} ${t("unit.letters")}`}
              note={t("note.speechSegments", { n: formatCount(totals.speech_segments) })}
            />
          </dl>
        </div>
        <Trend days={days} avg={summary.active_days > 0 ? totals.output_chars / summary.active_days : null} />
      </div>
    </Panel>
  );
}

function Fact({ label, value, note }: { label: string; value: string; note?: string }) {
  return (
    <div className="fact">
      <dt>{label}</dt>
      <dd>
        {value}
        {note && <small>{note}</small>}
      </dd>
    </div>
  );
}

/**
 * The window's daily output, one column per day, with the day being read highlighted: today until the pointer or the arrow keys pick another.
 * Drawn in HTML rather than SVG so its labels keep their size when the panel narrows.
 */
function Trend({ days, avg }: { days: Day[]; avg: number | null }) {
  const { t } = useI18n();
  const [active, setActive] = useState<number | null>(null);
  const last = days.length - 1;
  const shown = Math.min(active ?? last, last);
  const day = days[shown];
  const totals = days.map((d) => d.pinyin.chars + d.speech.chars);
  const top = niceMax(Math.max(0, ...totals));
  const sum = totals.reduce((a, b) => a + b, 0);

  const onKeyDown = (event: KeyboardEvent) => {
    const keys: Record<string, number> = { ArrowLeft: Math.max(0, shown - 1), ArrowRight: Math.min(last, shown + 1), Home: 0, End: last };
    if (event.key === "Escape") return setActive(null);
    const next = keys[event.key];
    if (next === undefined) return;
    event.preventDefault();
    setActive(next);
  };

  if (!day) return null;
  return (
    <figure className="trend" data-no-nav>
      <figcaption className="trend-head">
        <span className="trend-title">{t("chart.dailyOutput")}</span>
        <span className="trend-readout" aria-live="polite">
          {shortDate(day.date)}
          {shown === last ? ` · ${t("overview.trend.today")}` : ""} · {t("series.pinyin")} {formatCount(day.pinyin.chars)} · {t("series.speech")} {formatCount(day.speech.chars)}{" "}
          {t("chart.readoutTotal", { n: formatCount(totals[shown] ?? 0), unit: t("unit.chars") })}
        </span>
      </figcaption>
      <div
        className="trend-plot"
        role="group"
        tabIndex={0}
        aria-label={t("chart.aria", { title: t("chart.dailyOutput"), days: days.length, n: formatCount(sum), unit: t("unit.chars") })}
        aria-describedby="trend-keys"
        onKeyDown={onKeyDown}
        onPointerLeave={() => setActive(null)}
        onBlur={() => setActive(null)}
      >
        <span className="trend-max" aria-hidden="true">
          {formatCount(top)}
        </span>
        {days.map((d, i) => {
          const total = totals[i] ?? 0;
          return (
            <div key={d.date} className={`trend-col${i === shown ? " is-active" : ""}`} onPointerEnter={() => setActive(i)}>
              {total > 0 && (
                <span className="trend-bar" style={{ height: `${(total / top) * 100}%` }}>
                  <i className="seg seg--speech" style={{ flexGrow: d.speech.chars }} />
                  <i className="seg seg--pinyin" style={{ flexGrow: d.pinyin.chars }} />
                </span>
              )}
            </div>
          );
        })}
        {avg !== null && avg > 0 && (
          <div className="trend-avg" style={{ bottom: `${Math.min(100, (avg / top) * 100)}%` } as CSSProperties} aria-hidden="true">
            <span>{t("overview.trend.avg", { n: formatCount(Math.round(avg)) })}</span>
          </div>
        )}
      </div>
      <p id="trend-keys" className="sr-only">
        {t("overview.trend.keys")}
      </p>
      <div className="trend-axis" aria-hidden="true">
        <span>{shortDate(days[0]!.date)}</span>
        <span className="legend">
          <span className="legend-item">
            <i className="swatch" style={{ background: "var(--series-pinyin)" }} />
            {t("series.pinyin")}
          </span>
          <span className="legend-item">
            <i className="swatch" style={{ background: "var(--series-speech)" }} />
            {t("series.speech")}
          </span>
        </span>
        <span>{t("overview.trend.today")}</span>
      </div>
    </figure>
  );
}

// ---- Pinyin quality ----

const RANKS = [
  { key: "r0", label: "quality.rank.1", color: "--lab-mint" },
  { key: "r1_2", label: "quality.rank.2", color: "--lab-cobalt" },
  { key: "r3_4", label: "quality.rank.3", color: "--lab-amber" },
  { key: "r5_9", label: "quality.rank.4", color: "--lab-tangerine" },
  { key: "r10_plus", label: "quality.rank.5", color: "--lab-berry" },
] as const;

function QualityPanel({ days, decisions, navigate }: { days: number; decisions: number; navigate: Navigate }) {
  const { t } = useI18n();
  const load = useReport(loadQuality, days, decisions);
  return (
    <Panel id="quality" tone="mint" icon={<Gauge />} title={t("nav.quality.pinyin")} href="#/quality/pinyin" navigate={navigate}>
      <Loaded load={load}>{(q) => <QualityBody q={q} />}</Loaded>
    </Panel>
  );
}

function QualityBody({ q }: { q: PinyinQuality }) {
  const { t } = useI18n();
  if (q.decisions + q.undone === 0) return <p className="panel-empty">{t("quality.empty", { days: q.days })}</p>;
  const total = RANKS.reduce((n, r) => n + q.ranks[r.key], 0);
  const hint = qualityHints(q, t)[0];
  const parts = RANKS.filter((r) => q.ranks[r.key] > 0).map((r) => ({ ...r, share: q.ranks[r.key] / total }));
  const summary = parts.map((p) => `${t(p.label)} ${Math.round(p.share * 100)}%`).join(", ");
  return (
    <>
      <p className="figure">
        <span className="figure-value">{formatRate(q.first_choice, q.decisions)}</span>
        <span className="unit">{t("quality.hitRate")}</span>
      </p>
      <dl className="facts facts--pair">
        <Fact label={t("quality.mrr")} value={q.mrr.toFixed(3)} />
        <Fact label={t("quality.undoRate")} value={pct(candidateUndoRate(q))} />
      </dl>
      {total > 0 && (
        <>
          <div className="rank" role="img" aria-label={`${t("quality.rank.title")}: ${summary}`}>
            {parts.map((p) => (
              <i key={p.key} style={{ flexGrow: p.share, background: `var(${p.color})` }} />
            ))}
          </div>
          <ul className="rank-legend" aria-hidden="true">
            {parts.map((p) => (
              <li key={p.key}>
                <i className="swatch" style={{ background: `var(${p.color})` }} />
                {t(p.label)} <b>{Math.round(p.share * 100)}%</b>
              </li>
            ))}
          </ul>
        </>
      )}
      {hint && (
        <p className="panel-hint">
          <Lightbulb aria-hidden="true" />
          <span>{hint}</span>
        </p>
      )}
    </>
  );
}

// ---- Speech engines ----

function SpeechPanel({ data, navigate }: { data: Snapshot; navigate: Navigate }) {
  const { t } = useI18n();
  const load = useReport(loadSpeechReport, data.summary.days, data.status.decisions);
  const speech = data.summary.totals.speech;
  return (
    <Panel id="speech" tone="tangerine" icon={<Mic />} title={t("nav.quality.speech")} href="#/quality/speech" navigate={navigate}>
      <Loaded load={load}>{(r) => <SpeechBody r={r} confirm={formatSeconds(speech.deliberation_ms_total, speech.human_confirm)} />}</Loaded>
    </Panel>
  );
}

function SpeechBody({ r, confirm }: { r: SpeechReport; confirm: string }) {
  const { t, rich } = useI18n();
  if (r.decisions + r.undone === 0 && lostUtterances(r) + r.partial === 0) return <p className="panel-empty">{t("speech.empty", { days: r.days })}</p>;
  if (r.comparable === 0) return <p className="panel-empty">{t("speech.noCompare", { n: formatCount(r.decisions) })}</p>;
  const rec = recommendEngine(r.engines);
  const engines = Object.entries(r.engines)
    .sort((a, b) => b[1].human_won - a[1].human_won || b[1].lanes - a[1].lanes || a[0].localeCompare(b[0]))
    .slice(0, 4);
  return (
    <>
      <p className="figure">
        <span className="figure-value">{pct(cardsAvoided(r))}</span>
        <span className="unit">{t("speech.agreed")}</span>
      </p>
      <dl className="facts facts--pair">
        <Fact label={t("speech.lost")} value={formatCount(lostUtterances(r))} />
        <Fact label={t("tile.confirmTime")} value={confirm} />
        <Fact label={t("speech.undone")} value={pct(speechUndoRate(r))} />
      </dl>
      <p className="panel-note">
        {rec.kind === "engine"
          ? rich(
              "speech.recommend.engine",
              {
                engine: rec.engine,
                rate: pct(rec.rate),
                cards: formatCount(rec.cards),
                runnerUp: rec.runnerUp ? t("speech.recommend.runnerUp", { engine: rec.runnerUp.engine, rate: pct(rec.runnerUp.rate) }) : "",
              },
              { b: (s, i) => <strong key={i}>{s}</strong> },
            )
          : t("speech.recommend.notEnough", { cards: formatCount(rec.cards), min: MIN_HUMAN_CARDS })}
      </p>
      {engines.length > 0 && (
        <>
          <p className="panel-caption">{t("overview.speech.caption")}</p>
          <ul className="engines">
            {engines.map(([name, e]) => {
              const rate = e.human_cards > 0 ? e.human_won / e.human_cards : null;
              return (
                <li key={name}>
                  <span className="engine-name">{name}</span>
                  <span className="engine-bar" aria-hidden="true">
                    <i style={{ width: `${(rate ?? 0) * 100}%` }} />
                  </span>
                  <span className="engine-n">
                    {rate === null ? t("overview.speech.noPick") : pct(rate)}
                    {e.answered.count > 0 && <span className="engine-time"> · {seconds(e.answered.p50_ms)}</span>}
                  </span>
                </li>
              );
            })}
          </ul>
        </>
      )}
    </>
  );
}

// ---- Rhythm ----

function RhythmPanel({ days, decisions, navigate }: { days: number; decisions: number; navigate: Navigate }) {
  const { t } = useI18n();
  const load = useReport(loadHourly, days, decisions);
  return (
    <Panel id="rhythm" tone="indigo" icon={<Clock />} title={t("nav.stats.hourly")} href="#/stats/hourly" navigate={navigate}>
      <Loaded load={load}>{(h) => <RhythmBody h={h} />}</Loaded>
    </Panel>
  );
}

const hourLabel = (hour: number): string => `${String(hour).padStart(2, "0")}:00`;

function RhythmBody({ h }: { h: Hourly }) {
  const { t } = useI18n();
  const peak = Math.max(0, ...h.hours.map((x) => x.output_chars));
  if (peak === 0) return <p className="panel-empty">{t("hourly.empty", { days: h.days })}</p>;
  const busiest = h.hours.reduce((best, x) => (x.output_chars > best.output_chars ? x : best), h.hours[0]!);
  const total = h.hours.reduce((n, x) => n + x.output_chars, 0);
  return (
    <>
      <p className="figure">
        <span className="figure-value">{hourLabel(busiest.hour)}</span>
        <span className="unit">{t("hourly.busiest")}</span>
      </p>
      <p className="muted">{t("hourly.busiest.note", { chars: formatCount(busiest.output_chars), share: formatRate(busiest.output_chars, total) })}</p>
      <ol className="rhythm" role="img" aria-label={`${t("hourly.chart")}: ${t("hourly.busiest")} ${hourLabel(busiest.hour)}`}>
        {h.hours.map((x) => (
          <li
            key={x.hour}
            className={x.hour === busiest.hour ? "is-peak" : undefined}
            title={t("hourly.tooltip", { label: hourLabel(x.hour), chars: formatCount(x.output_chars), pinyin: formatCount(x.pinyin_decisions), speech: formatCount(x.speech_decisions) })}
          >
            <span className="rhythm-bar">
              <i style={{ height: `${Math.max(x.output_chars > 0 ? 4 : 0, (x.output_chars / peak) * 100)}%` }} />
            </span>
            <span className="rhythm-label">{x.hour % 6 === 0 ? String(x.hour).padStart(2, "0") : ""}</span>
          </li>
        ))}
      </ol>
    </>
  );
}

// ---- Data health ----

function HealthPanel({ status, navigate }: { status: Status; navigate: Navigate }) {
  const { t, locale } = useI18n();
  const tag = LOCALES.find((l) => l.value === locale)!.intl;
  const now = Date.now();
  const gaps = status.gaps > 0 || status.boot_changes > 0;
  const stale = isStale(status.last_ms, now);
  const attention = gaps || stale;
  const StateIcon = attention ? TriangleAlert : CircleCheck;
  const ago = status.last_ms !== null ? formatAgo(status.last_ms, now, tag) : "";
  return (
    <Panel id="health" tone={attention ? "amber" : "cobalt"} icon={<Activity />} title={t("nav.status")} href="#/status" navigate={navigate} className={gaps ? "panel--warn" : undefined}>
      <p className={`health-state ${attention ? "is-warn" : "is-ok"}`}>
        <StateIcon aria-hidden="true" />
        {t(gaps ? "health.warn" : stale ? "health.stale" : "health.ok")}
      </p>
      <dl className="facts facts--list">
        <Fact
          label={t("health.latest")}
          value={status.last_ms !== null ? ago : t("health.never")}
          note={status.last_ms !== null ? formatTime(status.last_ms) : undefined}
        />
        <Fact label={t("health.files")} value={formatCount(status.files)} />
        <Fact label={t("health.decisions")} value={formatCount(status.decisions)} />
        <Fact label={t("health.restarts")} value={formatCount(status.boot_changes)} />
        <Fact label={t("health.lost")} value={formatCount(status.missed_events)} />
        <Fact label={t("health.skipped")} value={formatCount(status.skipped_lines)} />
      </dl>
      {gaps && (
        <p className="panel-note">
          {t("footer.gaps", { boots: formatCount(status.boot_changes), gaps: formatCount(status.gaps), lost: formatCount(status.missed_events) })}
        </p>
      )}
      {stale && <p className="panel-note">{t("health.stale.note", { ago })}</p>}
      {status.skipped_lines > 0 && <p className="panel-note">{t("footer.skipped", { n: formatCount(status.skipped_lines) })}</p>}
      <p className="muted panel-foot">{t("health.refresh")}</p>
    </Panel>
  );
}
