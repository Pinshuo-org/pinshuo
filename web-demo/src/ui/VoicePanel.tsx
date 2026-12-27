/** The voice panel: what is being heard, who has answered, and the choice when the engines differ. */
import { differences, VOICE_ENGINES, type Lane } from "../ime/voice";
import type { Strings } from "../strings";
import type { useVoice } from "./useVoice";

export function VoicePanel({ voice, text }: { voice: ReturnType<typeof useVoice>; text: Strings }) {
  const { state } = voice;
  if (state.phase === "idle") return null;

  if (state.phase === "choosing") {
    const { options, kind } = state.result;
    return (
      <div className="ime-card voice" data-tour="choice">
        <p className="voice-title">
          <span>{kind === "majority" ? text.majority : text.choose}</span>
          {state.countdown !== null && <span className="tag">{text.countdown.replace("{{n}}", String(state.countdown))}</span>}
        </p>
        <ol>
          {options.map((option, index) => (
            <li key={option.text}>
              <button type="button" data-tour={`choice-${index}`} aria-current={index === state.highlight} onClick={() => voice.accept(index)}>
                <span className="who">
                  {option.engines.map((id) => (
                    <b key={id} style={{ color: VOICE_ENGINES[id].color }}>
                      {VOICE_ENGINES[id].name}
                    </b>
                  ))}
                  <span className="number">{index + 1}</span>
                </span>
                <span className="sentence">
                  {differences(option.text, options[index === 0 ? 1 : 0]!.text).map((run, i) => (run.differs ? <mark key={i}>{run.text}</mark> : run.text))}
                </span>
              </button>
            </li>
          ))}
        </ol>
        <p className="hints">
          <span>
            <kbd>1 2</kbd> {text.select}
          </span>
          <span>
            <kbd>↑↓</kbd> {text.move}
          </span>
          <span>
            <kbd>Enter</kbd> {text.confirm}
          </span>
          <button type="button" className="discard" onClick={voice.cancel}>
            {text.none} <kbd>Esc</kbd>
          </button>
        </p>
      </div>
    );
  }

  const lanes: Lane[] = state.sample.lanes;
  const draft = lanes[0]!.text;
  return (
    <div className="ime-card voice" data-tour="voice">
      <p className="voice-title" role="status">
        <span className={state.phase === "recording" ? "rec on" : "rec"} aria-hidden="true" />
        <span>{state.phase === "recording" ? text.listening : state.phase === "recognizing" ? text.recognizing : text.allAgree}</span>
        {state.phase === "recording" && (
          <span className="wave" aria-hidden="true">
            {Array.from({ length: 18 }, (_, i) => (
              <i key={i} style={{ animationDelay: `${(i * 97) % 600}ms` }} />
            ))}
          </span>
        )}
      </p>
      <p className="draft">{state.phase === "recording" ? draft.slice(0, state.heard) || "…" : draft}</p>
      <p className="engines">
        {lanes.map((lane, i) => {
          const engine = VOICE_ENGINES[lane.engine];
          const done = state.phase === "agreed" || (state.phase === "recognizing" && i < state.answered);
          return (
            <span key={lane.engine} style={{ color: engine.color, borderColor: engine.color }}>
              {engine.name}
              {state.phase !== "recording" && ` · ${done ? text.done : text.waiting}`}
            </span>
          );
        })}
      </p>
    </div>
  );
}
