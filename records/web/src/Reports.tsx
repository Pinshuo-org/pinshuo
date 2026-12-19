import { useEffect, useState, type ReactNode } from "react";
import {
  loadHourly,
  loadQuality,
  loadSpeechReport,
  type Hourly,
  type PinyinQuality,
  type Spread,
  type SpeechReport,
  type Tally,
} from "./api";
import { Distribution } from "./Distribution";
import { formatCount, formatRate } from "./format";
import { candidateUndoRate, cardsAvoided, failureRate, lostUtterances, MIN_HUMAN_CARDS, qualityHints, ratio, recommendEngine, silentRate, timeoutRate, undoRate } from "./insights";

type Load<T> = { state: "loading" } | { state: "error"; message: string } | { state: "ok"; data: T };

/** Loads a report for the statistics window; reloads when the window or the number of decisions changes (the app refreshes the count every 30 seconds). */
function useReport<T>(loader: (days: number, signal: AbortSignal) => Promise<T>, days: number, decisions: number): Load<T> {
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
  if (load.state === "loading") return <p role="status" className="loading-card">Loading report…</p>;
  if (load.state === "error") {
    return (
      <p role="alert" className="notice error">
        <span>Could not load the report ({load.message}).</span>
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
  const extra = rows.some((r) => r[2] !== undefined);
  return (
    <section className="table-section" aria-label={title}>
      <h2>{title}</h2>
      <div className="table-wrap">
        <table>
          <thead>
            <tr>
              <th scope="col">{firstColumn}</th>
              <th scope="col">Selections</th>
              <th scope="col">First-choice hit</th>
              <th scope="col">Undone</th>
              <th scope="col">Undo rate</th>
              {extra && <th scope="col">Only source</th>}
            </tr>
          </thead>
          <tbody>
            {rows.map(([name, t, more]) => (
              <tr key={name}>
                <th scope="row">{name}</th>
                <td>{formatCount(t.decisions)}</td>
                <td>{formatRate(t.first_choice, t.decisions)}</td>
                <td>{formatCount(t.undone)}</td>
                <td>{pct(undoRate(t))}</td>
                {extra && <td>{more ?? "—"}</td>}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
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
  if (q.decisions + q.undone === 0) {
    return <p className="notice"><span>No pinyin selections in the last {q.days} days.</span></p>;
  }
  const hints = qualityHints(q);
  // Only selections made in the candidate list can be undone, so the rate is taken over those.
  const undone = candidateUndoRate(q);
  const fromPanel = q.by_input.segments.decisions;
  return (
    <>
      <section className="tiles" aria-label="Pinyin quality">
        <StatTile tone="mint" label="First-choice hit rate" value={formatRate(q.first_choice, q.decisions)} note={`${formatCount(q.decisions)} selections${fromPanel > 0 ? `, ${formatCount(fromPanel)} of them reported by the panel` : ""}`} />
        <StatTile tone="cobalt" label="Mean reciprocal rank" value={q.mrr.toFixed(3)} note="1 is always the first candidate; 0.5 is on average the second" />
        <StatTile tone="berry" label="Undo rate" value={pct(undone)} note={`${formatCount(q.undone)} selections undone by Backspace`} />
        <StatTile
          tone="amber"
          label="From your personal lexicon"
          value={formatRate(q.lexicon.decisions, q.decisions)}
          note={`undo rate ${pct(undoRate(q.lexicon))} against ${pct(undoRate(q.non_lexicon))} for other words`}
        />
      </section>
      {hints.length > 0 && (
        <section className="notice" aria-label="Observations">
          <ul className="hints">
            {hints.map((h) => (
              <li key={h}>{h}</li>
            ))}
          </ul>
        </section>
      )}
      <Distribution
        title="Where the chosen word was in the candidate list"
        tone="cobalt"
        badge="Rank"
        ordered
        counts={{
          "1st": q.ranks.r0,
          "2nd to 3rd": q.ranks.r1_2,
          "4th to 5th": q.ranks.r3_4,
          "6th to 10th": q.ranks.r5_9,
          "Beyond 10th": q.ranks.r10_plus,
        }}
        empty="No selections"
      />
      <TallyTable
        title="By input path"
        firstColumn="Path"
        rows={[
          ["Candidate list", q.by_input.candidate_list],
          ["Panel segments", q.by_input.segments],
        ]}
      />
      <TallyTable title="By word length" firstColumn="Letters consumed" rows={q.by_length.map((l) => [l.label, l])} />
      <TallyTable
        title="By source backend"
        firstColumn="Backend"
        rows={Object.entries(q.by_source)
          .sort((a, b) => b[1].decisions - a[1].decisions)
          .map(([name, t]) => [name, t, `${formatCount(t.sole)} (${formatRate(t.sole, t.decisions)})`])}
      />
      <TallyTable
        title="By number of fused backends"
        firstColumn="Backends"
        rows={Object.entries(q.by_backends)
          .sort((a, b) => Number(a[0]) - Number(b[0]))
          .map(([n, t]) => [n === "0" ? "Not reported" : n, t])}
      />
      <p className="muted">
        A word given by several backends counts for each of them. "Only source" is how often a backend was the only one that offered the chosen word, which is what you lose if you switch it off.
      </p>
    </>
  );
}

export function SpeechComparePage({ days, decisions }: { days: number; decisions: number }) {
  const load = useReport(loadSpeechReport, days, decisions);
  return <Waiting load={load}>{(r) => <SpeechCompareView r={r} />}</Waiting>;
}

export function SpeechCompareView({ r }: { r: SpeechReport }) {
  if (r.decisions === 0 && lostUtterances(r) + r.partial === 0) {
    return <p className="notice"><span>No speech decisions in the last {r.days} days.</span></p>;
  }
  if (r.comparable === 0) {
    return (
      <p className="notice">
        <span>
          {formatCount(r.decisions)} speech decisions, but none had two engines with a result, so there is nothing to compare. Turn on a second speech engine to compare them.
        </span>
      </p>
    );
  }
  const rec = recommendEngine(r.engines);
  const engines = Object.entries(r.engines).sort((a, b) => b[1].human_won - a[1].human_won || a[0].localeCompare(b[0]));
  const wins: Record<string, number> = {};
  for (const [name, e] of engines) wins[name] = e.human_won;
  return (
    <>
      <section className="tiles" aria-label="Speech comparison">
        <StatTile tone="mint" label="Engines agreed" value={pct(cardsAvoided(r))} note={`${formatCount(r.unanimous)} of ${formatCount(r.comparable)} comparable utterances needed no choice`} />
        <StatTile tone="tangerine" label="Engines disagreed" value={formatCount(r.contested)} note={`${formatCount(r.human)} of them were decided by a person`} />
        <StatTile
          tone="amber"
          label="Utterances with no text"
          value={formatCount(lostUtterances(r))}
          note={`heard nothing ${formatCount(r.no_speech)} · every engine failed ${formatCount(r.all_failed)} · cancelled while waiting ${formatCount(r.cancelled)}`}
        />
        <StatTile
          tone="cobalt"
          label="Key held / waited"
          value={spread(r.hold)}
          note={`median / 90th percentile of the key press · after release you waited ${spread(r.wait)}`}
        />
        <StatTile
          tone="berry"
          label="You overrode the majority"
          value={pct(ratio(r.overrode_majority, r.human))}
          note={`${formatCount(r.overrode_majority)} of ${formatCount(r.human)} decisions you made by hand`}
        />
      </section>
      <section className="notice" aria-label="Recommendation">
        <span>
          {rec.kind === "engine" ? (
            <>
              <strong>{rec.engine}</strong> was picked on {pct(rec.rate)} of the {formatCount(rec.cards)} choice cards you decided by hand
              {rec.runnerUp ? `, ahead of ${rec.runnerUp.engine} (${pct(rec.runnerUp.rate)})` : ""}. It is the best candidate for the default engine.
            </>
          ) : (
            <>
              Not enough hand-decided choice cards yet to recommend an engine (the busiest engine has {formatCount(rec.cards)}; at least {MIN_HUMAN_CARDS} are needed).
            </>
          )}
        </span>
      </section>
      <Distribution title="Times each engine's text was chosen by you" tone="tangerine" badge="Hand-picked" counts={wins} empty="No hand-decided choice cards yet" />
      <section className="table-section" aria-label="Engine comparison">
        <h2>Engine by engine</h2>
        <div className="table-wrap">
          <table>
            <thead>
              <tr>
                <th scope="col">Engine</th>
                <th scope="col">Utterances</th>
                <th scope="col">Failed</th>
                <th scope="col">Timed out</th>
                <th scope="col">No result</th>
                <th scope="col">Answers in (median / 90th)</th>
                <th scope="col">Hand-decided cards</th>
                <th scope="col">Picked</th>
                <th scope="col">Pick rate</th>
                <th scope="col">Agrees with majority</th>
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
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </section>
      <p className="muted">
        "Failed" counts engines that answered with an error and "Timed out" the ones that had not answered when the wait ended; "No result" counts the times an engine heard nothing while others did, or answered with blank text.
        Only choice cards you decided yourself carry a label: an automatic choice says nothing about which engine was right. "Majority" is the text that more engines gave than any other.
        "Answers in" is measured from the moment the key was released, only for engines that answered.
      </p>
    </>
  );
}

export function HourlyPage({ days, decisions }: { days: number; decisions: number }) {
  const load = useReport(loadHourly, days, decisions);
  return <Waiting load={load}>{(h) => <HourlyView h={h} />}</Waiting>;
}

export function HourlyView({ h }: { h: Hourly }) {
  const peak = Math.max(0, ...h.hours.map((x) => x.output_chars));
  if (peak === 0) {
    return <p className="notice"><span>No output in the last {h.days} days.</span></p>;
  }
  const busiest = h.hours.reduce((best, x) => (x.output_chars > best.output_chars ? x : best), h.hours[0]!);
  const total = h.hours.reduce((n, x) => n + x.output_chars, 0);
  const label = (hour: number) => `${String(hour).padStart(2, "0")}:00`;
  return (
    <>
      <section className="tiles" aria-label="Hourly rhythm">
        <StatTile tone="cobalt" label="Busiest hour" value={label(busiest.hour)} note={`${formatCount(busiest.output_chars)} chars, ${formatRate(busiest.output_chars, total)} of the period`} />
        <StatTile tone="tangerine" label="Speech share at that hour" value={formatRate(busiest.speech_decisions, busiest.speech_decisions + busiest.pinyin_decisions)} note={`${formatCount(busiest.speech_decisions)} speech · ${formatCount(busiest.pinyin_decisions)} pinyin selections`} />
      </section>
      <section className="hour-chart" aria-label="Output by hour of the day">
        <h2>Output by hour of the day</h2>
        <ol>
          {h.hours.map((x) => (
            <li key={x.hour} title={`${label(x.hour)} · ${formatCount(x.output_chars)} chars · ${formatCount(x.pinyin_decisions)} pinyin · ${formatCount(x.speech_decisions)} speech`}>
              <span className="hour-bar" aria-hidden="true">
                <i style={{ height: `${Math.max(x.output_chars > 0 ? 3 : 0, (x.output_chars / peak) * 100)}%` }} />
              </span>
              <span className="hour-label">{x.hour % 3 === 0 ? String(x.hour).padStart(2, "0") : ""}</span>
              <span className="sr-only">
                {label(x.hour)}: {formatCount(x.output_chars)} chars
              </span>
            </li>
          ))}
        </ol>
        <p className="muted">Summed over the last {h.days} days, in your local time. The bars show characters; speech is counted by utterance and pinyin by selection in the tooltips.</p>
      </section>
    </>
  );
}
