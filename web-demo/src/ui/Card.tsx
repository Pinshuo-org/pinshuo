/** The pinyin candidate window, drawn the way frontends/ui draws it. */
import { PINYIN_ENGINES, sources } from "../ime/multi";
import { PAGE_SIZE, pickedText, type Composition } from "../ime/pinyin";
import type { Decoded } from "../pinyin/engine";
import type { Strings } from "../strings";

export function Card(props: { state: Composition; decoded: Decoded; multi: boolean; text: Strings; onPick: (index: number) => void }) {
  const { state, decoded, multi, text, onPick } = props;
  const first = Math.floor(state.highlight / PAGE_SIZE) * PAGE_SIZE;
  const wanxiang = decoded.list.map((candidate) => candidate.text);
  const marks = decoded.list.slice(first, first + PAGE_SIZE).map((candidate) => (multi ? sources(state.letters, candidate.text, wanxiang) : null));
  const scripted = marks.some((mark) => mark !== null);
  return (
    <div className="ime-card" data-tour="card">
      <p className="preedit">
        {pickedText(state)}
        {decoded.preedit}
        <span className="caret" aria-hidden="true" />
      </p>
      <ol aria-label="candidates">
        {decoded.list.slice(first, first + PAGE_SIZE).map((candidate, i) => {
          const index = first + i;
          const mark = marks[i];
          return (
            <li key={candidate.text}>
              <button type="button" data-tour={`candidate-${index}`} aria-current={index === state.highlight} onMouseDown={(event) => event.preventDefault()} onClick={() => onPick(index)}>
                <span className="number">{i + 1}</span>
                <span className="word">{candidate.text}</span>
                {index === 0 && (mark?.length ?? 0) > 1 && <span className="tag">{text.preferred}</span>}
                {mark && (
                  <span className="dots" aria-label={mark.map((engine) => PINYIN_ENGINES[engine]!.name).join(", ")}>
                    {PINYIN_ENGINES.map((engine, n) => (
                      <i key={engine.id} style={mark.includes(n) ? { background: engine.color, borderColor: engine.color } : undefined} />
                    ))}
                  </span>
                )}
                {index === state.highlight && <kbd>{text.space}</kbd>}
              </button>
            </li>
          );
        })}
      </ol>
      <p className="engines">
        {PINYIN_ENGINES.slice(0, scripted ? PINYIN_ENGINES.length : 1).map((engine) => (
          <span key={engine.id} style={{ color: engine.color, borderColor: engine.color }}>
            {engine.name}
          </span>
        ))}
        {decoded.list.length > PAGE_SIZE && (
          <span className="page">
            {first / PAGE_SIZE + 1} / {Math.ceil(decoded.list.length / PAGE_SIZE)}
          </span>
        )}
      </p>
    </div>
  );
}
