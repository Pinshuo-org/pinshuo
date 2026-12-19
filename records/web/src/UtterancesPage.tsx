import { useEffect, useState } from "react";
import { loadUtterances, utteranceAudioUrl, type Utterance, type UtterancePage } from "./api";
import { formatCount, formatTime } from "./format";
import { useI18n, type MessageKey } from "./i18n";

const PAGE_SIZE = 20;

const SELECTION_KEYS: Record<string, MessageKey> = {
  human_confirm: "mode.humanConfirm",
  auto_agreed: "mode.autoAgreed",
  auto_countdown: "mode.autoCountdown",
  pick_lane: "mode.pickLane",
  single_engine: "mode.singleEngine",
};

const MISS_KEYS: Record<string, MessageKey> = {
  no_speech: "utt.miss.no_speech",
  all_failed: "utt.miss.all_failed",
  cancelled: "utt.miss.cancelled",
  partial: "utt.miss.partial",
};

type Load = { state: "loading" } | { state: "error"; message: string } | { state: "ok"; page: UtterancePage };

/** 12.3 KiB, 4.5 MiB. */
export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MiB`;
}

const seconds = (ms: number): string => `${(ms / 1000).toFixed(1)} s`;

/**
 * The utterances page (decision 0058): every retained utterance with what each engine heard, what was chosen, and a player.
 */
export function UtterancesPage() {
  const { t } = useI18n();
  const [pageIndex, setPageIndex] = useState(0);
  const [load, setLoad] = useState<Load>({ state: "loading" });

  useEffect(() => {
    const controller = new AbortController();
    loadUtterances({ limit: PAGE_SIZE, offset: pageIndex * PAGE_SIZE, signal: controller.signal }).then(
      (page) => setLoad({ state: "ok", page }),
      (error: unknown) => {
        if (controller.signal.aborted) return;
        setLoad({ state: "error", message: String(error) });
      },
    );
    return () => controller.abort();
  }, [pageIndex]);

  // One utterance plays at a time: starting one stops the others.
  const onlyOne = (event: React.SyntheticEvent<HTMLElement>) => {
    for (const audio of event.currentTarget.querySelectorAll("audio")) {
      if (audio !== event.target) audio.pause();
    }
  };

  const data = load.state === "ok" && load.page.enabled ? load.page : null;
  const totalPages = data ? Math.max(1, Math.ceil(data.total / PAGE_SIZE)) : 1;

  return (
    <section className="utt-section" aria-labelledby="utt-title">
      <div className="utt-head">
        <h2 id="utt-title">{t("utt.title")}</h2>
        {data && (
          <p className="muted">{t("utt.summary", { total: formatCount(data.total), audio: formatCount(data.with_audio), size: formatBytes(data.audio_bytes) })}</p>
        )}
      </div>
      {load.state === "error" && <p className="notice error">{t("utt.error", { message: load.message })}</p>}
      {load.state === "ok" && !load.page.enabled && <p className="notice">{t("utt.off")}</p>}
      {data && data.items.length === 0 && <p className="muted vocab-empty">{t("utt.empty")}</p>}
      {data && data.items.length > 0 && (
        <>
          <ol className="utt-list" onPlayCapture={onlyOne}>
            {data.items.map((u) => (
              <UtteranceRow key={u.id} u={u} />
            ))}
          </ol>
          <div className="vocab-pager">
            <span className="muted">{t("vocab.page", { page: pageIndex + 1, pages: totalPages })}</span>
            <div className="vocab-pager-btns">
              <button type="button" disabled={pageIndex === 0} onClick={() => setPageIndex((p) => Math.max(0, p - 1))}>
                {t("vocab.prev")}
              </button>
              <button type="button" disabled={pageIndex + 1 >= totalPages} onClick={() => setPageIndex((p) => p + 1)}>
                {t("vocab.next")}
              </button>
            </div>
          </div>
        </>
      )}
    </section>
  );
}

function UtteranceRow({ u }: { u: Utterance }) {
  const { t } = useI18n();
  const time = formatTime(u.time_ms);
  const selection = u.selection && SELECTION_KEYS[u.selection] ? t(SELECTION_KEYS[u.selection]!) : null;
  const length = u.audio?.duration_ms ?? (u.hold_ms > 0 ? u.hold_ms : null);
  return (
    <li className={`utt-row${u.kind === "miss" ? " utt-miss" : ""}`}>
      <div className="utt-meta">
        <time dateTime={new Date(u.time_ms).toISOString()}>{time}</time>
        {length !== null && <span>{seconds(length)}</span>}
        {u.hold_ms > 0 && <span className="muted">{t("utt.held", { s: seconds(u.hold_ms) })}</span>}
        {selection && <span className="lang-tag lang-tag--en">{selection}</span>}
        {u.kind === "miss" && <span className="lang-tag lang-tag--zh">{MISS_KEYS[u.miss_kind ?? ""] ? t(MISS_KEYS[u.miss_kind ?? ""]!) : (u.miss_kind ?? "")}</span>}
        {u.rechosen && <span className="muted">{t("utt.rechosen")}</span>}
        {u.undone && <span className="muted">{t("utt.undone")}</span>}
      </div>
      {u.kind === "speech" && <p className="utt-text">{u.text || t("utt.noText")}</p>}
      {u.audio ? (
        <audio controls preload="none" src={utteranceAudioUrl(u.id)} aria-label={t("utt.audioLabel", { time })} />
      ) : (
        <p className="muted utt-noaudio">{t("utt.noAudio")}</p>
      )}
      {u.kind === "speech" && u.chosen_engines.length > 0 && <p className="muted">{t("utt.engines", { engines: u.chosen_engines.join(", ") })}</p>}
      {u.lanes.length > 0 && (
        <details>
          <summary>{t("utt.lanes")}</summary>
          <ul className="utt-lanes">
            {u.lanes.map((lane) => (
              <li key={lane.engine} className={u.chosen_engines.includes(lane.engine) ? "utt-chosen" : undefined}>
                <strong>{lane.engine}</strong>
                <span>{lane.text || t("utt.noText")}</span>
                {u.chosen_engines.includes(lane.engine) && <em>{t("utt.chosen")}</em>}
              </li>
            ))}
          </ul>
        </details>
      )}
      {u.miss_engines.length > 0 && (
        <p className="muted">{u.miss_engines.map((e) => `${e.engine}: ${e.reason}`).join(" · ")}</p>
      )}
    </li>
  );
}
