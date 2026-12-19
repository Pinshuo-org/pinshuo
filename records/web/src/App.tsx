import { useEffect, useState } from "react";
import { loadSnapshot, type Snapshot } from "./api";
import { BarChart, type Series } from "./BarChart";
import { formatCount, formatRate, formatTime, isActive } from "./format";
import { Distribution } from "./Distribution";
import { LocaleProvider, useI18n, type Translate } from "./i18n";
import { Overview } from "./Overview";
import { HourlyPage, PinyinQualityPage, SpeechComparePage } from "./Reports";
import { ThemeProvider } from "./theme";
import { VocabularySection } from "./VocabularySection";
import { AppSidebar } from "./AppSidebar";
import { hrefOf, isLeafGroup, type NavPage } from "./nav";
import { ArrowLeft } from "lucide-react";
import { MORPH_NAME, useHashRoute, type Navigate } from "./useHashRoute";
import { UtterancesPage } from "./UtterancesPage";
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

const outputSeries = (t: Translate): Series[] => [
  { key: "pinyin", label: t("series.pinyin"), color: "--series-pinyin", value: (d) => d.pinyin.chars },
  { key: "speech", label: t("series.speech"), color: "--series-speech", value: (d) => d.speech.chars },
];
const inputSeries = (t: Translate): Series[] => [
  { key: "letters", label: t("series.inputLetters"), color: "--series-pinyin", value: (d) => d.pinyin.letters },
];
const speechSeries = (t: Translate): Series[] => [
  { key: "segments", label: t("series.speechSegments"), color: "--series-speech", value: (d) => d.speech.decisions },
];

type Load = { state: "loading" } | { state: "error"; message: string } | { state: "ok"; data: Snapshot };

/** The page with its language and theme providers; both read the stored choice, then the browser's. */
export function App() {
  return (
    <LocaleProvider>
      <ThemeProvider>
        <AppShell />
      </ThemeProvider>
    </LocaleProvider>
  );
}

function AppShell() {
  const { t } = useI18n();
  const [range, setRange] = useState<number>(30);
  const [load, setLoad] = useState<Load>({ state: "loading" });
  const { group, page, navigate, morphing } = useHashRoute();
  const pageTitle = t(page.titleKey);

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

  // Scroll to the top on page change.
  useEffect(() => {
    window.scrollTo?.({ top: 0 });
  }, [page]);

  // Put the title on the browser tab; it follows the page language too.
  useEffect(() => {
    document.title = `${pageTitle} · ${t("app.title")}`;
  }, [pageTitle, t]);

  return (
    <TooltipProvider delayDuration={200}>
      <SidebarProvider>
        <AppSidebar activeGroup={group} activePage={page} />
        <SidebarInset>
          <header className="top">
            <div className="top-nav">
              <SidebarTrigger aria-label={t("app.toggleMenu")} />
              <Separator orientation="vertical" className="top-sep" />
              <Breadcrumb>
                <BreadcrumbList>
                  {!isLeafGroup(group) && (
                    <>
                      <BreadcrumbItem className="hidden sm:inline-flex">
                        <BreadcrumbLink href={hrefOf(group.pages[0]!)}>{t(group.titleKey)}</BreadcrumbLink>
                      </BreadcrumbItem>
                      <BreadcrumbSeparator className="hidden sm:block" />
                    </>
                  )}
                  <BreadcrumbItem>
                    <BreadcrumbPage>{pageTitle}</BreadcrumbPage>
                  </BreadcrumbItem>
                </BreadcrumbList>
              </Breadcrumb>
            </div>
            <div className="top-actions">
              {load.state === "ok" && (
                <span className="live-pill" aria-label={t("app.liveStatus")}>
                  <span className="live-dot" aria-hidden="true" />
                  {t("app.decisions", { n: formatCount(load.data.status.decisions) })}
                </span>
              )}
              {page.usesRange && (
                <div className="range" role="group" aria-label={t("app.range")}>
                  {RANGES.map((n) => (
                    <button key={n} type="button" aria-pressed={range === n} onClick={() => setRange(n)}>
                      {t("app.lastDays", { n })}
                    </button>
                  ))}
                </div>
              )}
            </div>
          </header>
          <div className="page" style={morphing ? { viewTransitionName: MORPH_NAME } : undefined}>
            <div className="page-head">
              <h1 className="page-title">{pageTitle}</h1>
              {page.id !== "overview" && (
                // A plain link: the route hook turns arriving on the overview into the way back from a panel.
                <a className="back-link" href="#/overview">
                  <ArrowLeft aria-hidden="true" />
                  {t("app.backToOverview")}
                </a>
              )}
            </div>
            {load.state === "loading" && (
              <p role="status" className="loading-card">
                <PulseIcon />
                {t("app.loading")}
              </p>
            )}
            {load.state === "error" && (
              <p role="alert" className="notice error">
                <AlertIcon />
                <span>{t("app.loadError", { message: load.message })}</span>
              </p>
            )}
            {load.state === "ok" && <PageView page={page} data={load.data} navigate={navigate} />}
          </div>
        </SidebarInset>
      </SidebarProvider>
    </TooltipProvider>
  );
}

function PageView({ page, data, navigate }: { page: NavPage; data: Snapshot; navigate: Navigate }) {
  const { t, rich } = useI18n();
  const { days, summary, status } = data;
  // The data status page must stay viewable even with no data: that is when the user needs to find out why.
  if (status.decisions === 0 && page.id !== "status" && page.id !== "utterances") {
    return (
      <p className="notice">
        <InfoIcon />
        <span>{rich("app.noData", undefined, { code: (s, i) => <code key={i}>{s}</code> })}</span>
      </p>
    );
  }
  const totals = summary.totals;
  const outputChart = <BarChart title={t("chart.dailyOutput")} unit={t("unit.chars")} days={days} series={outputSeries(t)} />;
  switch (page.id) {
    case "overview":
      // The overview carries its own data-health panel, so it has no footer.
      return <Overview data={data} navigate={navigate} />;
    case "stats-output":
      return (
        <>
          {outputChart}
          <Footer status={status} />
        </>
      );
    case "stats-input":
      return (
        <>
          <div className="pair">
            <BarChart title={t("chart.dailyPinyinInput")} unit={t("unit.letters")} days={days} series={inputSeries(t)} width={360} />
            <BarChart title={t("chart.dailySpeechSegments")} unit={t("unit.segments")} days={days} series={speechSeries(t)} width={360} />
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
    case "stats-hourly":
      return (
        <>
          <HourlyPage days={summary.days} decisions={status.decisions} />
          <Footer status={status} />
        </>
      );
    case "quality-pinyin":
      return (
        <>
          <PinyinQualityPage days={summary.days} decisions={status.decisions} />
          <Footer status={status} />
        </>
      );
    case "quality-speech":
      return (
        <>
          <SpeechComparePage days={summary.days} decisions={status.decisions} />
          <Footer status={status} />
        </>
      );
    case "engines-pinyin":
      return (
        <>
          <Distribution
            title={t("dist.pinyinSources")}
            tone="cobalt"
            badge={t("badge.pinyinEngine")}
            counts={summary.pinyin_sources}
            empty={t("dist.pinyinSources.empty")}
          />
          <Footer status={status} />
        </>
      );
    case "engines-speech":
      return (
        <>
          <Distribution
            title={t("dist.speechEngines")}
            tone="tangerine"
            badge={t("badge.speechEngine")}
            counts={summary.speech_engines}
            empty={t("dist.noSpeech")}
          />
          <Footer status={status} />
        </>
      );
    case "engines-selection":
      return (
        <>
          <Distribution
            title={t("dist.selectionModes")}
            tone="mint"
            badge={t("badge.interaction")}
            counts={{
              [t("mode.humanConfirm")]: totals.speech.human_confirm,
              [t("mode.autoAgreed")]: totals.speech.auto_agreed,
              [t("mode.autoCountdown")]: totals.speech.auto_countdown,
              [t("mode.pickLane")]: totals.speech.pick_lane,
              [t("mode.singleEngine")]: totals.speech.single_engine,
            }}
            empty={t("dist.noSpeech")}
          />
          <Footer status={status} />
        </>
      );
    case "vocab-all":
    case "vocab-zh":
    case "vocab-en":
      // Remount when switching language pages, so the filter returns to that page's initial language.
      return <VocabularySection key={page.id} decisions={status.decisions} initialLang={page.lang ?? "all"} />;
    case "utterances":
      return <UtterancesPage />;
    case "status":
      return <Footer status={status} />;
  }
}

function DailyTable({ days }: { days: Snapshot["days"] }) {
  const { t } = useI18n();
  return (
    <section className="table-section" aria-labelledby="table-title">
      <h2 id="table-title">{t("nav.stats.daily")}</h2>
      <div className="table-wrap">
        <table>
          <thead>
            <tr>
              <th scope="col">{t("col.date")}</th>
              <th scope="col">{t("col.inputLetters")}</th>
              <th scope="col">{t("col.speechSegments")}</th>
              <th scope="col">{t("col.outputChars")}</th>
              <th scope="col">
                <span className="col-dot" style={{ background: "var(--series-pinyin)" }} aria-hidden="true" />
                {t("col.pinyinChars")}
              </th>
              <th scope="col">
                <span className="col-dot" style={{ background: "var(--series-speech)" }} aria-hidden="true" />
                {t("col.speechChars")}
              </th>
              <th scope="col">{t("col.firstChoice")}</th>
              <th scope="col">{t("col.undone")}</th>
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

function Footer({ status }: { status: Snapshot["status"] }) {
  const { t } = useI18n();
  const gaps = status.gaps > 0 || status.boot_changes > 0;
  return (
    <footer>
      <p className="muted">
        {t("footer.data", {
          files: formatCount(status.files),
          decisions: formatCount(status.decisions),
          latest: status.last_ms !== null ? t("footer.latest", { time: formatTime(status.last_ms) }) : "",
        })}
      </p>
      {gaps && (
        <p className="notice warn">
          <AlertIcon />
          <span>
            {t("footer.gaps", {
              boots: formatCount(status.boot_changes),
              gaps: formatCount(status.gaps),
              lost: formatCount(status.missed_events),
            })}
          </span>
        </p>
      )}
      {status.skipped_lines > 0 && <p className="muted">{t("footer.skipped", { n: formatCount(status.skipped_lines) })}</p>}
    </footer>
  );
}

function PulseIcon() {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M3 12h4l3-7 4 14 3-7h4" />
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
