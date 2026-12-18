import type { ReactNode } from "react";
import { useEffect, useState } from "react";
import { loadSnapshot, type Counts, type Snapshot } from "./api";
import { BarChart, type Series } from "./BarChart";
import { formatCount, formatRate, formatSeconds, formatTime, isActive } from "./format";
import { VocabularySection } from "./VocabularySection";
import { AppSidebar } from "./AppSidebar";
import { hrefOf, isLeafGroup, type NavPage } from "./nav";
import { useHashRoute } from "./useHashRoute";
import {
  Breadcrumb,
  BreadcrumbItem,
  BreadcrumbLink,
  BreadcrumbList,
  BreadcrumbPage,
  BreadcrumbSeparator,
} from "@/components/ui/breadcrumb";
import { Separator } from "@/components/ui/separator";
import { SidebarInset, SidebarProvider, SidebarTrigger } from "@/components/ui/sidebar";
import { TooltipProvider } from "@/components/ui/tooltip";

const RANGES = [7, 30, 90] as const;
const REFRESH_MS = 30_000;

const OUTPUT_SERIES: Series[] = [
  { key: "pinyin", label: "Pinyin", color: "--series-pinyin", value: (d) => d.pinyin.chars },
  { key: "speech", label: "Speech", color: "--series-speech", value: (d) => d.speech.chars },
];
const INPUT_SERIES: Series[] = [
  { key: "letters", label: "Pinyin input letters", color: "--series-pinyin", value: (d) => d.pinyin.letters },
];
const SPEECH_SERIES: Series[] = [
  { key: "segments", label: "Speech segments", color: "--series-speech", value: (d) => d.speech.decisions },
];

type Load = { state: "loading" } | { state: "error"; message: string } | { state: "ok"; data: Snapshot };
type Tone = "cobalt" | "berry" | "indigo" | "amber" | "mint" | "tangerine";

export function App() {
  const [range, setRange] = useState<number>(30);
  const [load, setLoad] = useState<Load>({ state: "loading" });
  const { group, page } = useHashRoute();

  useEffect(() => {
    let controller = new AbortController();
    const run = () => {
      controller.abort();
      controller = new AbortController();
      const { signal } = controller;
      loadSnapshot(range, signal).then(
        (data) => setLoad({ state: "ok", data }),
        (error: unknown) => {
          if (signal.aborted) return;
          // Keep the old data when a refresh fails; show the error page only if the first load fails.
          setLoad((prev) => (prev.state === "ok" ? prev : { state: "error", message: String(error) }));
        },
      );
    };
    run();
    const timer = setInterval(run, REFRESH_MS);
    return () => {
      clearInterval(timer);
      controller.abort();
    };
  }, [range]);

  // Scroll to the top on page change and put the title on the browser tab.
  useEffect(() => {
    document.title = `${page.title} · Pinshuo Records`;
    window.scrollTo?.({ top: 0 });
  }, [page]);

  return (
    <TooltipProvider delayDuration={200}>
      <SidebarProvider>
        <AppSidebar activeGroup={group} activePage={page} />
        <SidebarInset>
          <header className="top">
            <div className="top-nav">
              <SidebarTrigger aria-label="Expand or collapse menu" />
              <Separator orientation="vertical" className="top-sep" />
              <Breadcrumb>
                <BreadcrumbList>
                  {!isLeafGroup(group) && (
                    <>
                      <BreadcrumbItem className="hidden sm:inline-flex">
                        <BreadcrumbLink href={hrefOf(group.pages[0]!)}>{group.title}</BreadcrumbLink>
                      </BreadcrumbItem>
                      <BreadcrumbSeparator className="hidden sm:block" />
                    </>
                  )}
                  <BreadcrumbItem>
                    <BreadcrumbPage>{page.title}</BreadcrumbPage>
                  </BreadcrumbItem>
                </BreadcrumbList>
              </Breadcrumb>
            </div>
            <div className="top-actions">
              {load.state === "ok" && (
                <span className="live-pill" aria-label="Live statistics status">
                  <span className="live-dot" aria-hidden="true" />
                  {formatCount(load.data.status.decisions)} decisions
                </span>
              )}
              {page.usesRange && (
                <div className="range" role="group" aria-label="Statistics range">
                  {RANGES.map((n) => (
                    <button key={n} type="button" aria-pressed={range === n} onClick={() => setRange(n)}>
                      Last {n} days
                    </button>
                  ))}
                </div>
              )}
            </div>
          </header>
          <div className="page">
            <h1 className="page-title">{page.title}</h1>
            {load.state === "loading" && (
              <p role="status" className="loading-card">
                <PulseIcon />
                Loading event statistics…
              </p>
            )}
            {load.state === "error" && (
              <p role="alert" className="notice error">
                <AlertIcon />
                <span>Could not load statistics ({load.message}). Is the records center service running?</span>
              </p>
            )}
            {load.state === "ok" && <PageView page={page} data={load.data} />}
          </div>
        </SidebarInset>
      </SidebarProvider>
    </TooltipProvider>
  );
}

function PageView({ page, data }: { page: NavPage; data: Snapshot }) {
  const { days, summary, status } = data;
  // The data status page must stay viewable even with no data: that is when the user needs to find out why.
  if (status.decisions === 0 && page.id !== "status") {
    return (
      <p className="notice">
        <InfoIcon />
        <span>
          No data yet. Set <code>export_listen</code> in <code>gateway.toml</code> to turn on export, and start the collector (<code>--profile collector</code>),
          statistics will appear here after a few inputs.
        </span>
      </p>
    );
  }
  const t = summary.totals;
  switch (page.id) {
    case "overview":
      return (
        <>
          <Overview data={data} />
          <BarChart title="Daily output" unit="chars" days={days} series={OUTPUT_SERIES} />
          <Footer status={status} />
        </>
      );
    case "stats-output":
      return (
        <>
          <BarChart title="Daily output" unit="chars" days={days} series={OUTPUT_SERIES} />
          <Footer status={status} />
        </>
      );
    case "stats-input":
      return (
        <>
          <div className="pair">
            <BarChart title="Daily pinyin input" unit="letters" days={days} series={INPUT_SERIES} width={360} />
            <BarChart title="Daily speech segments" unit="segments" days={days} series={SPEECH_SERIES} width={360} />
          </div>
          <Footer status={status} />
        </>
      );
    case "stats-daily":
      return (
        <>
          <DailyTable days={days} />
          <Footer status={status} />
        </>
      );
    case "engines-pinyin":
      return (
        <>
          <Distribution
            title="Pinyin candidate source backends"
            tone="cobalt"
            badge="Pinyin engine"
            counts={summary.pinyin_sources}
            empty="No sources recorded (candidates added from the personal lexicon have no source)"
          />
          <Footer status={status} />
        </>
      );
    case "engines-speech":
      return (
        <>
          <Distribution
            title="Chosen speech engines"
            tone="tangerine"
            badge="Speech engine"
            counts={summary.speech_engines}
            empty="No speech decisions yet"
          />
          <Footer status={status} />
        </>
      );
    case "engines-selection":
      return (
        <>
          <Distribution
            title="Speech selection modes"
            tone="mint"
            badge="Interaction"
            counts={{
              "Manual confirm": t.speech.human_confirm,
              "All lanes agree": t.speech.auto_agreed,
              "Auto after countdown": t.speech.auto_countdown,
              "Lane picked": t.speech.pick_lane,
              "Single engine": t.speech.single_engine,
            }}
            empty="No speech decisions yet"
          />
          <Footer status={status} />
        </>
      );
    case "vocab-all":
    case "vocab-zh":
    case "vocab-en":
      // Remount when switching language pages, so the filter returns to that page's initial language.
      return <VocabularySection key={page.id} decisions={status.decisions} initialLang={page.lang ?? "all"} />;
    case "status":
      return <Footer status={status} />;
  }
}

function Overview({ data }: { data: Snapshot }) {
  const { days, summary } = data;
  const today = days[days.length - 1];
  const t = summary.totals;
  const avgOutput = summary.active_days > 0 ? Math.round(t.output_chars / summary.active_days) : 0;
  return (
    <section className="tiles" aria-label="Overview">
      <Tile
        label="Today's output"
        badge="Today · output"
        tone="cobalt"
        focus
        icon={<SparkIcon />}
        value={today?.output_chars ?? 0}
        unit="chars"
        note={`pinyin ${formatCount(today?.pinyin.chars ?? 0)} · speech ${formatCount(today?.speech.chars ?? 0)}`}
      />
      <Tile
        label="Today's input"
        badge="Today · input"
        tone="berry"
        focus
        icon={<PulseIcon />}
        value={today?.input_letters ?? 0}
        unit="letters"
        note={`speech ${formatCount(today?.speech_segments ?? 0)} segments`}
      />
      <Tile
        label={`Last ${summary.days} days output`}
        badge="Period · output"
        tone="indigo"
        icon={<LayersIcon />}
        value={t.output_chars}
        unit="chars"
        note={`${summary.active_days} active days, ${formatCount(avgOutput)} chars per day on average`}
      />
      <Tile
        label={`Last ${summary.days} days input`}
        badge="Period · input"
        tone="amber"
        icon={<KeyboardIcon />}
        value={t.input_letters}
        unit="letters"
        note={`speech ${formatCount(t.speech_segments)} segments`}
      />
      <TextTile
        label="Pinyin first-choice hit rate"
        badge="Pinyin · accuracy"
        tone="mint"
        icon={<TargetIcon />}
        value={formatRate(t.pinyin.first_choice, t.pinyin.decisions)}
        note={`${formatCount(t.pinyin.decisions)} selections, ${formatCount(t.pinyin.undone)} undone`}
      />
      <TextTile
        label="Speech confirmation time"
        badge="Speech · confirm"
        tone="tangerine"
        icon={<ClockIcon />}
        value={formatSeconds(t.speech.deliberation_ms_total, t.speech.human_confirm)}
        note={`manual ${formatCount(t.speech.human_confirm)} · auto ${formatCount(autoCount(t))} segments`}
      />
    </section>
  );
}

function DailyTable({ days }: { days: Snapshot["days"] }) {
  return (
    <section className="table-section" aria-labelledby="table-title">
      <h2 id="table-title">Daily breakdown</h2>
      <div className="table-wrap">
        <table>
          <thead>
            <tr>
              <th scope="col">Date</th>
              <th scope="col">Input letters</th>
              <th scope="col">Speech segments</th>
              <th scope="col">Output chars</th>
              <th scope="col">
                <span className="col-dot" style={{ background: "var(--series-pinyin)" }} aria-hidden="true" />
                Pinyin chars
              </th>
              <th scope="col">
                <span className="col-dot" style={{ background: "var(--series-speech)" }} aria-hidden="true" />
                Speech chars
              </th>
              <th scope="col">First-choice hit</th>
              <th scope="col">Undone</th>
            </tr>
          </thead>
          <tbody>
            {[...days].reverse().map((d) => (
              <tr key={d.date} className={isActive(d) ? undefined : "idle"}>
                <th scope="row">{d.date}</th>
                <td>{formatCount(d.input_letters)}</td>
                <td>{formatCount(d.speech_segments)}</td>
                <td>{formatCount(d.output_chars)}</td>
                <td>{formatCount(d.pinyin.chars)}</td>
                <td>{formatCount(d.speech.chars)}</td>
                <td>{formatRate(d.pinyin.first_choice, d.pinyin.decisions)}</td>
                <td>{formatCount(d.pinyin.undone)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </section>
  );
}

function autoCount(c: Counts): number {
  const s = c.speech;
  return s.auto_agreed + s.auto_countdown + s.pick_lane + s.single_engine;
}

function Tile(props: {
  label: string;
  badge: string;
  tone: Tone;
  focus?: boolean;
  icon: ReactNode;
  value: number;
  unit: string;
  note: string;
}) {
  return (
    <div className={`tile tone-${props.tone}${props.focus ? " tile--focus" : ""}`}>
      <div className="tile-head">
        <div className="tile-label">{props.label}</div>
        <span className="lab-badge">
          {props.icon}
          {props.badge}
        </span>
      </div>
      <div className="tile-value">
        {formatCount(props.value)}
        <span className="unit">{props.unit}</span>
      </div>
      <div className="tile-note">{props.note}</div>
    </div>
  );
}

function TextTile(props: {
  label: string;
  badge: string;
  tone: Tone;
  icon: ReactNode;
  value: string;
  note: string;
}) {
  return (
    <div className={`tile tone-${props.tone}`}>
      <div className="tile-head">
        <div className="tile-label">{props.label}</div>
        <span className="lab-badge">
          {props.icon}
          {props.badge}
        </span>
      </div>
      <div className="tile-value">{props.value}</div>
      <div className="tile-note">{props.note}</div>
    </div>
  );
}

function Distribution({
  title,
  tone,
  badge,
  counts,
  empty,
}: {
  title: string;
  tone: "cobalt" | "tangerine" | "mint";
  badge: string;
  counts: Record<string, number>;
  empty: string;
}) {
  const rows = Object.entries(counts)
    .filter(([, n]) => n > 0)
    .sort((a, b) => b[1] - a[1]);
  const max = rows[0]?.[1] ?? 1;
  const total = rows.reduce((acc, [, n]) => acc + n, 0);
  return (
    <div className={`dist dist--${tone} tone-${tone}`}>
      <div className="dist-head">
        <h2>{title}</h2>
        <span className="lab-badge">{badge}</span>
      </div>
      {rows.length === 0 ? (
        <p className="muted">{empty}</p>
      ) : (
        <ul>
          {rows.map(([name, n]) => (
            <li key={name}>
              <span className="dist-name">{name}</span>
              <span className="dist-bar" aria-hidden="true">
                <i style={{ width: `${(n / max) * 100}%` }} />
              </span>
              <span className="dist-n">
                {formatCount(n)}
                <span className="dist-pct">{total > 0 ? `${Math.round((n / total) * 100)}%` : ""}</span>
              </span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function Footer({ status }: { status: Snapshot["status"] }) {
  const gaps = status.gaps > 0 || status.boot_changes > 0;
  return (
    <footer>
      <p className="muted">
        Data: {formatCount(status.files)} files, {formatCount(status.decisions)} decisions
        {status.last_ms !== null && <>, latest at {formatTime(status.last_ms)}</>}
        . Refreshes every 30 seconds.
      </p>
      {gaps && (
        <p className="notice warn">
          <AlertIcon />
          <span>
            Data has gaps: the Gateway restarted {formatCount(status.boot_changes)} times, the buffer was overwritten {formatCount(status.gaps)} times (lost {formatCount(status.missed_events)} events),
            statistics for those periods are low.
          </span>
        </p>
      )}
      {status.skipped_lines > 0 && <p className="muted">{formatCount(status.skipped_lines)} lines could not be read and were skipped.</p>}
    </footer>
  );
}

function SparkIcon() {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M12 3v4M12 17v4M4.9 7l3.5 2M15.6 15l3.5 2M4.9 17l3.5-2M15.6 9l3.5-2" />
    </svg>
  );
}

function PulseIcon() {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M3 12h4l3-7 4 14 3-7h4" />
    </svg>
  );
}

function LayersIcon() {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="m12 3 8 4.5-8 4.5-8-4.5L12 3Z" />
      <path d="m4 12 8 4.5 8-4.5" />
      <path d="m4 16.5 8 4.5 8-4.5" />
    </svg>
  );
}

function KeyboardIcon() {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <rect x="3" y="6" width="18" height="12" rx="2" />
      <path d="M7 10h.01M11 10h.01M15 10h.01M7 14h10" />
    </svg>
  );
}

function TargetIcon() {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <circle cx="12" cy="12" r="8" />
      <circle cx="12" cy="12" r="3" />
    </svg>
  );
}

function ClockIcon() {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <circle cx="12" cy="12" r="9" />
      <path d="M12 7v5l3 2" />
    </svg>
  );
}

function AlertIcon() {
  return (
    <svg className="notice-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M12 9v4M12 17h.01" />
      <path d="M10.3 3.9 2.4 17.5A2 2 0 0 0 4.1 20.5h15.8a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0Z" />
    </svg>
  );
}

function InfoIcon() {
  return (
    <svg className="notice-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <circle cx="12" cy="12" r="9" />
      <path d="M12 16v-4M12 8h.01" />
    </svg>
  );
}
