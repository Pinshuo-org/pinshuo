import { useEffect, useState, type ReactNode } from "react";
import {
  loadHourly,
  loadQuality,
  loadSpeechReport,
  type Hourly,
  type FollowUp,
  type PinyinQuality,
  type UndoFollowUp,
  type Spread,
  type EngineReport,
  type SpeechReport,
  type Tally,
} from "./api";
import { Distribution } from "./Distribution";
import { formatCount, formatRate } from "./format";
import { useI18n } from "./i18n";
import { candidateUndoRate, cardsAvoided, engineUndoRate, failureRate, lostUtterances, MIN_HUMAN_CARDS, qualityHints, ratio, recommendEngine, silentRate, speechUndoRate, timeoutRate, undoRate } from "./insights";

export type Load<T> = { state: "loading" } | { state: "error"; message: string } | { state: "ok"; data: T };

/** Loads a report for the statistics window; reloads when the window or the number of decisions changes (the app refreshes the count every 30 seconds). */
export function useReport<T>(loader: (days: number, signal: AbortSignal) => Promise<T>, days: number, decisions: number): Load<T> {
  const [load, setLoad] = useState<Load<T>>({ state: "loading" });
  useEffect(() => {
    const controller = new AbortController();
    loader(days, controller.signal).then(
      (data) => setLoad({ state: "ok", data }),
      (error: unknown) => {
        if (controller.signal.aborted) return;
        setLoad((prev) => (prev.state === "ok" ? prev : { state: "error", message: String(error) }));
      },
    );
    return () => controller.abort();
    // `loader` is a module-level function, so it never changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [days, decisions]);
  return load;
}

function Waiting<T>({ load, children }: { load: Load<T>; children: (data: T) => ReactNode }) {
  const { t } = useI18n();
  if (load.state === "loading") return <p role="status" className="loading-card">{t("report.loading")}</p>;
  if (load.state === "error") {
    return (
      <p role="alert" className="notice error">
        <span>{t("report.error", { message: load.message })}</span>
      </p>
    );
  }
  return <>{children(load.data)}</>;
}

/** "1.2 s / 3.4 s", or a dash when nothing was measured. */
function spread(s: Spread | undefined): string {
  if (!s || s.count === 0) return "—";
  const sec = (ms: number) => `${(ms / 1000).toFixed(1)} s`;
  return `${sec(s.p50_ms)} / ${sec(s.p90_ms)}`;
}

function pct(value: number | null): string {
  return value === null ? "—" : `${(value * 100).toFixed(1)}%`;
}

function StatTile({ label, value, note, tone }: { label: string; value: string; note: string; tone: string }) {
  return (
    <div className={`tile tone-${tone}`}>
      <div className="tile-head">
        <div className="tile-label">{label}</div>
      </div>
      <div className="tile-value">{value}</div>
      <div className="tile-note">{note}</div>
    </div>
  );
}

function TallyTable({ title, firstColumn, rows }: { title: string; firstColumn: string; rows: Array<[string, Tally, ReactNode?]> }) {
  const { t } = useI18n();
  const extra = rows.some((r) => r[2] !== undefined);
  return (
    <section className="table-section" aria-label={title}>
      <h2>{title}</h2>
      <div className="table-wrap">
        <table>
          <thead>
            <tr>
              <th scope="col">{firstColumn}</th>
              <th scope="col">{t("col.selections")}</th>
              <th scope="col">{t("col.firstChoice")}</th>
              <th scope="col">{t("col.undone")}</th>
              <th scope="col">{t("col.undoRate")}</th>
              {extra && <th scope="col">{t("col.onlySource")}</th>}
            </tr>
          </thead>
          <tbody>
            {rows.map(([name, tally, more]) => (
              <tr key={name}>
                <th scope="row">{name}</th>
                <td>{formatCount(tally.decisions)}</td>
                <td>{formatRate(tally.first_choice, tally.decisions)}</td>
                <td>{formatCount(tally.undone)}</td>
                <td>{pct(undoRate(tally))}</td>
                {extra && <td>{more ?? "—"}</td>}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </section>
  );
}

const FOLLOW_UPS = ["same_letters_first", "same_letters_lower", "other_letters", "speech", "none"] as const;

function UndoFollowUpTable({ u }: { u: UndoFollowUp }) {
  const { t } = useI18n();
  const rows: Array<[string, FollowUp]> = [
    [t("quality.undoAfter.first"), u.undone_first],
    [t("quality.undoAfter.lower"), u.undone_lower],
  ];
  const total = (f: FollowUp) => FOLLOW_UPS.reduce((sum, k) => sum + f[k], 0);
  if (rows.every(([, f]) => total(f) === 0)) return null;
  const title = t("quality.undoAfter");
  return (
    <section className="table-section" aria-label={title}>
      <h2>{title}</h2>
      <div className="table-wrap">
        <table>
          <thead>
            <tr>
              <th scope="col">{t("quality.undoAfter.col")}</th>
              <th scope="col">{t("col.undone")}</th>
              {FOLLOW_UPS.map((k) => (
                <th scope="col" key={k}>
                  {t(`quality.undoAfter.${k}`)}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.map(([name, f]) => (
              <tr key={name}>
                <th scope="row">{name}</th>
                <td>{formatCount(total(f))}</td>
                {FOLLOW_UPS.map((k) => (
                  <td key={k}>{formatCount(f[k])}</td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <p className="muted">{t("quality.undoAfter.note", { s: String(Math.round(u.window_ms / 1000)) })}</p>
    </section>
  );
}

export function PinyinQualityPage({ days, decisions }: { days: number; decisions: number }) {
  const load = useReport(loadQuality, days, decisions);
  return (
    <Waiting load={load}>
      {(q) => <PinyinQualityView q={q} />}
    </Waiting>
  );
}

export function PinyinQualityView({ q }: { q: PinyinQuality }) {
  const { t } = useI18n();
  if (q.decisions + q.undone === 0) {
    return <p className="notice"><span>{t("quality.empty", { days: q.days })}</span></p>;
  }
  const hints = qualityHints(q, t);
  // Only selections made in the candidate list can be undone, so the rate is taken over those.
  const undone = candidateUndoRate(q);
  const fromPanel = q.by_input.segments.decisions;
  return (
    <>
      <section className="tiles" aria-label={t("quality.aria")}>
        <StatTile
          tone="mint"
          label={t("quality.hitRate")}
          value={formatRate(q.first_choice, q.decisions)}
          note={fromPanel > 0 ? t("quality.hitRate.notePanel", { n: formatCount(q.decisions), panel: formatCount(fromPanel) }) : t("quality.hitRate.note", { n: formatCount(q.decisions) })}
        />
        <StatTile tone="cobalt" label={t("quality.mrr")} value={q.mrr.toFixed(3)} note={t("quality.mrr.note")} />
        <StatTile tone="berry" label={t("quality.undoRate")} value={pct(undone)} note={t("quality.undoRate.note", { n: formatCount(q.undone) })} />
        <StatTile
          tone="amber"
          label={t("quality.lexicon")}
          value={formatRate(q.lexicon.decisions, q.decisions)}
          note={t("quality.lexicon.note", { lexicon: pct(undoRate(q.lexicon)), other: pct(undoRate(q.non_lexicon)) })}
        />
      </section>
      {hints.length > 0 && (
        <section className="notice" aria-label={t("quality.observations")}>
          <ul className="hints">
            {hints.map((h) => (
              <li key={h}>{h}</li>
            ))}
          </ul>
        </section>
      )}
      <Distribution
        title={t("quality.rank.title")}
        tone="cobalt"
        badge={t("quality.rank.badge")}
        ordered
        counts={{
          [t("quality.rank.1")]: q.ranks.r0,
          [t("quality.rank.2")]: q.ranks.r1_2,
          [t("quality.rank.3")]: q.ranks.r3_4,
          [t("quality.rank.4")]: q.ranks.r5_9,
          [t("quality.rank.5")]: q.ranks.r10_plus,
        }}
        empty={t("quality.rank.empty")}
      />
      {fromPanel > 0 && <p className="muted">{t("quality.byInput.note")}</p>}
      <TallyTable
        title={t("quality.byInput")}
        firstColumn={t("quality.byInput.col")}
        rows={[
          [t("quality.byInput.list"), q.by_input.candidate_list],
          [t("quality.byInput.segments"), q.by_input.segments],
        ]}
      />
      {q.undo_follow_up && <UndoFollowUpTable u={q.undo_follow_up} />}
      <TallyTable title={t("quality.byLength")} firstColumn={t("quality.byLength.col")} rows={q.by_length.map((l) => [l.label, l])} />
      <TallyTable
        title={t("quality.bySource")}
        firstColumn={t("quality.bySource.col")}
        rows={Object.entries(q.by_source)
          .sort((a, b) => b[1].decisions - a[1].decisions)
          .map(([name, tally]) => [name, tally, `${formatCount(tally.sole)} (${formatRate(tally.sole, tally.decisions)})`])}
      />
      <TallyTable
        title={t("quality.byBackends")}
        firstColumn={t("quality.byBackends.col")}
        rows={Object.entries(q.by_backends)
          .sort((a, b) => Number(a[0]) - Number(b[0]))
          .map(([n, tally]) => [n === "0" ? t("quality.byBackends.none") : n, tally])}
      />
      <p className="muted">{t("quality.footnote")}</p>
    </>
  );
}

export function SpeechComparePage({ days, decisions }: { days: number; decisions: number }) {
  const load = useReport(loadSpeechReport, days, decisions);
  return <Waiting load={load}>{(r) => <SpeechCompareView r={r} />}</Waiting>;
}

/** Answer times split by how long the key was held: tells a slower engine from longer speech. */
function AnswersByHoldTable({ engines }: { engines: Array<[string, EngineReport]> }) {
  const { t } = useI18n();
  const rows = engines.filter(([, e]) => e.answered_by_hold?.some((b) => b.count > 0));
  if (rows.length === 0) return null;
  const labels = rows[0]![1].answered_by_hold!.map((b) => b.label);
  const title = t("speech.byHold");
  return (
    <section className="table-section" aria-label={title}>
      <h2>{title}</h2>
      <div className="table-wrap">
        <table>
          <thead>
            <tr>
              <th scope="col">{t("col.engine")}</th>
              {labels.map((label) => (
                <th scope="col" key={label}>
                  {label} s
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.map(([name, e]) => (
              <tr key={name}>
                <th scope="row">{name}</th>
                {e.answered_by_hold!.map((b) => (
                  <td key={b.label}>{b.count > 0 ? `${spread(b)} (${formatCount(b.count)})` : "—"}</td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <p className="muted">{t("speech.byHold.note")}</p>
    </section>
  );
}

export function SpeechCompareView({ r }: { r: SpeechReport }) {
  const { t, rich } = useI18n();
  if (r.decisions + r.undone === 0 && lostUtterances(r) + r.partial === 0) {
    return <p className="notice"><span>{t("speech.empty", { days: r.days })}</span></p>;
  }
  const undoTile = (
    <StatTile
      tone="berry"
      label={t("speech.undone")}
      value={pct(speechUndoRate(r))}
      note={t("speech.undone.note", { n: formatCount(r.undone), total: formatCount(r.decisions + r.undone) })}
    />
  );
  if (r.comparable === 0) {
    return (
      <>
        <p className="notice">
          <span>{t("speech.noCompare", { n: formatCount(r.decisions) })}</span>
        </p>
        {r.decisions + r.undone > 0 && (
          <section className="tiles" aria-label={t("speech.aria")}>
            {undoTile}
          </section>
        )}
      </>
    );
  }
  const rec = recommendEngine(r.engines);
  const engines = Object.entries(r.engines).sort((a, b) => b[1].human_won - a[1].human_won || a[0].localeCompare(b[0]));
  const wins: Record<string, number> = {};
  for (const [name, e] of engines) wins[name] = e.human_won;
  return (
    <>
      <section className="tiles" aria-label={t("speech.aria")}>
        <StatTile tone="mint" label={t("speech.agreed")} value={pct(cardsAvoided(r))} note={t("speech.agreed.note", { unanimous: formatCount(r.unanimous), comparable: formatCount(r.comparable) })} />
        <StatTile tone="tangerine" label={t("speech.disagreed")} value={formatCount(r.contested)} note={t("speech.disagreed.note", { n: formatCount(r.human) })} />
        <StatTile
          tone="amber"
          label={t("speech.lost")}
          value={formatCount(lostUtterances(r))}
          note={t("speech.lost.note", { noSpeech: formatCount(r.no_speech), allFailed: formatCount(r.all_failed), cancelled: formatCount(r.cancelled) })}
        />
        <StatTile tone="cobalt" label={t("speech.hold")} value={spread(r.hold)} note={t("speech.hold.note", { wait: spread(r.wait) })} />
        {undoTile}
        <StatTile
          tone="berry"
          label={t("speech.overrode")}
          value={pct(ratio(r.overrode_majority, r.human))}
          note={t("speech.overrode.note", { n: formatCount(r.overrode_majority), total: formatCount(r.human) })}
        />
      </section>
      <section className="notice" aria-label={t("speech.recommendation")}>
        <span>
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
        </span>
      </section>
      <Distribution title={t("speech.picked.title")} tone="tangerine" badge={t("speech.picked.badge")} counts={wins} empty={t("speech.picked.empty")} />
      <section className="table-section" aria-label={t("speech.engineTable")}>
        <h2>{t("speech.engineByEngine")}</h2>
        <div className="table-wrap">
          <table>
            <thead>
              <tr>
                <th scope="col">{t("col.engine")}</th>
                <th scope="col">{t("col.utterances")}</th>
                <th scope="col">{t("col.failed")}</th>
                <th scope="col">{t("col.timedOut")}</th>
                <th scope="col">{t("col.noResult")}</th>
                <th scope="col">{t("col.answersIn")}</th>
                <th scope="col">{t("col.cards")}</th>
                <th scope="col">{t("col.picked")}</th>
                <th scope="col">{t("col.pickRate")}</th>
                <th scope="col">{t("col.agreesMajority")}</th>
                <th scope="col">{t("col.undoRate")}</th>
              </tr>
            </thead>
            <tbody>
              {engines.map(([name, e]) => (
                <tr key={name}>
                  <th scope="row">{name}</th>
                  <td>{formatCount(e.lanes)}</td>
                  <td>{pct(failureRate(e))}</td>
                  <td>{pct(timeoutRate(e))}</td>
                  <td>{pct(silentRate(e))}</td>
                  <td>{spread(e.answered)}</td>
                  <td>{formatCount(e.human_cards)}</td>
                  <td>{formatCount(e.human_won)}</td>
                  <td>{formatRate(e.human_won, e.human_cards)}</td>
                  <td>{formatRate(e.majority_agree, e.majority_cases)}</td>
                  <td>{pct(engineUndoRate(e))}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </section>
      <AnswersByHoldTable engines={engines} />
      <p className="muted">{t("speech.footnote")}</p>
    </>
  );
}

export function HourlyPage({ days, decisions }: { days: number; decisions: number }) {
  const load = useReport(loadHourly, days, decisions);
  return <Waiting load={load}>{(h) => <HourlyView h={h} />}</Waiting>;
}

export function HourlyView({ h }: { h: Hourly }) {
  const { t } = useI18n();
  const peak = Math.max(0, ...h.hours.map((x) => x.output_chars));
  if (peak === 0) {
    return <p className="notice"><span>{t("hourly.empty", { days: h.days })}</span></p>;
  }
  const busiest = h.hours.reduce((best, x) => (x.output_chars > best.output_chars ? x : best), h.hours[0]!);
  const total = h.hours.reduce((n, x) => n + x.output_chars, 0);
  const label = (hour: number) => `${String(hour).padStart(2, "0")}:00`;
  return (
    <>
      <section className="tiles" aria-label={t("hourly.aria")}>
        <StatTile tone="cobalt" label={t("hourly.busiest")} value={label(busiest.hour)} note={t("hourly.busiest.note", { chars: formatCount(busiest.output_chars), share: formatRate(busiest.output_chars, total) })} />
        <StatTile
          tone="tangerine"
          label={t("hourly.speechShare")}
          value={formatRate(busiest.speech_decisions, busiest.speech_decisions + busiest.pinyin_decisions)}
          note={t("hourly.speechShare.note", { speech: formatCount(busiest.speech_decisions), pinyin: formatCount(busiest.pinyin_decisions) })}
        />
      </section>
      <section className="hour-chart" aria-label={t("hourly.chart")}>
        <h2>{t("hourly.chart")}</h2>
        <ol>
          {h.hours.map((x) => (
            <li
              key={x.hour}
              title={t("hourly.tooltip", { label: label(x.hour), chars: formatCount(x.output_chars), pinyin: formatCount(x.pinyin_decisions), speech: formatCount(x.speech_decisions) })}
            >
              <span className="hour-bar" aria-hidden="true">
                <i style={{ height: `${Math.max(x.output_chars > 0 ? 3 : 0, (x.output_chars / peak) * 100)}%` }} />
              </span>
              <span className="hour-label">{x.hour % 3 === 0 ? String(x.hour).padStart(2, "0") : ""}</span>
              <span className="sr-only">{t("hourly.sr", { label: label(x.hour), chars: formatCount(x.output_chars) })}</span>
            </li>
          ))}
        </ol>
        <p className="muted">{t("hourly.note", { days: h.days })}</p>
      </section>
    </>
  );
}
