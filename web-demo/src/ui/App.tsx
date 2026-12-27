import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type KeyboardEvent } from "react";
import { choose, composing, EMPTY, press, type Composition, type Outcome } from "../ime/pinyin";
import { SAMPLES, type Sample } from "../ime/voice";
import { decode, parseDict, type Dict } from "../pinyin/engine";
import { STRINGS, storeLocale, type Locale } from "../strings";
import { cardColors, THEMES } from "../themes";
import { Card } from "./Card";
import { useVoice } from "./useVoice";
import { VoicePanel } from "./VoicePanel";

/** What the two typing buttons type. */
export const TYPING_SAMPLES = { nihao: "nihao", sentence: "jintiantianqihenhao" };
const TYPE_MS = 60;

export function App({ initialLocale, onLocale, initialDict }: { initialLocale: Locale; onLocale?: (locale: Locale) => void; initialDict?: Dict }) {
  const [locale, setLocale] = useState(initialLocale);
  const text = STRINGS[locale];
  const [dict, setDict] = useState<Dict | undefined>(initialDict);
  const [failed, setFailed] = useState(false);
  const [value, setValue] = useState("");
  const [state, setState] = useState<Composition>(EMPTY);
  const [chinese, setChinese] = useState(true);
  const [fullPunctuation, setFullPunctuation] = useState(true);
  const [translate, setTranslate] = useState(false);
  const [multi, setMulti] = useState(true);
  const [theme, setTheme] = useState("system");
  const [dark, setDark] = useState(true);
  const [voiceText, setVoiceText] = useState("");
  const [hostIme, setHostIme] = useState(false);
  const editor = useRef<HTMLTextAreaElement>(null);
  const caret = useRef<number | null>(null);
  // The composition and the editor's text are read by timers, which must not see an old render.
  const live = useRef({ state, value });
  live.current = { state, value };
  const typing = useRef<number[]>([]);

  useEffect(() => {
    if (dict) return;
    fetch(new URL("pinyin.txt", new URL(import.meta.env.BASE_URL, window.location.href)))
      .then((response) => {
        if (!response.ok) throw new Error(`HTTP ${response.status}`);
        return response.text();
      })
      .then((source) => setDict(parseDict(source)))
      .catch(() => setFailed(true));
  }, [dict]);

  useEffect(() => {
    document.documentElement.lang = locale === "zh" ? "zh-CN" : "en";
  }, [locale]);

  const decoded = useMemo(() => (dict && composing(state) ? decode(dict, state.letters) : undefined), [dict, state.letters]);

  /** Puts text where the caret is, replacing a selection. */
  const insert = useCallback((added: string) => {
    const box = editor.current;
    const current = live.current.value;
    const start = box?.selectionStart ?? current.length;
    const next = current.slice(0, start) + added + current.slice(box?.selectionEnd ?? start);
    caret.current = start + added.length;
    live.current.value = next;
    setValue(next);
  }, []);

  useLayoutEffect(() => {
    if (caret.current === null) return;
    editor.current?.setSelectionRange(caret.current, caret.current);
    caret.current = null;
  }, [value]);

  const apply = useCallback(
    (outcome: Outcome) => {
      live.current.state = outcome.next;
      setState(outcome.next);
      if (outcome.commit) {
        setVoiceText("");
        insert(outcome.commit);
      }
    },
    [insert],
  );

  const voice = useVoice(
    useCallback(
      (sample: Sample, heard: string) => {
        const committed = translate ? `${sample.english} ` : heard;
        setVoiceText(committed);
        insert(committed);
      },
      [insert, translate],
    ),
  );

  const stopTyping = () => {
    for (const timer of typing.current) window.clearTimeout(timer);
    typing.current = [];
  };
  useEffect(() => stopTyping, []);

  /** Types a sample one letter at a time and leaves the candidates open. */
  const typeSample = (letters: string) => {
    if (!dict) return;
    stopTyping();
    voice.cancel();
    setChinese(true);
    apply({ next: EMPTY, handled: true });
    typing.current = [...letters].map((letter, i) =>
      window.setTimeout(() => apply(press(dict, live.current.state, letter, { chinese: true, fullPunctuation })), i * TYPE_MS),
    );
  };

  const playVoice = (id: Sample["id"]) => {
    stopTyping();
    apply({ next: EMPTY, handled: true });
    voice.play(SAMPLES.find((sample) => sample.id === id)!);
  };

  const onKeyDown = (event: KeyboardEvent) => {
    if (event.nativeEvent.isComposing || event.key === "Process") return setHostIme(true);
    if (event.code === "AltRight") {
      event.preventDefault();
      if (!event.repeat && !composing(live.current.state)) voice.start();
      return;
    }
    if (voice.state.phase !== "idle" && voice.state.phase !== "agreed") {
      // While the voice panel is open the keyboard belongs to it.
      event.preventDefault();
      if (event.key === "Escape") voice.cancel();
      else if (event.key === "Enter") voice.accept();
      else if (/^[1-9]$/.test(event.key)) voice.accept(Number(event.key) - 1);
      else if (event.key === "ArrowDown") voice.move(1);
      else if (event.key === "ArrowUp") voice.move(-1);
      return;
    }
    if (!dict || event.ctrlKey || event.metaKey || event.altKey) return;
    const outcome = press(dict, live.current.state, event.key, { chinese, fullPunctuation });
    if (!outcome.handled) return;
    event.preventDefault();
    setHostIme(false);
    apply(outcome);
  };

  const onKeyUp = (event: KeyboardEvent) => {
    if (event.code !== "AltRight") return;
    event.preventDefault();
    voice.release();
  };

  /** Phone keyboards send no usable key codes: take the letters from the text they insert. */
  const onBeforeInput = (event: InputEvent) => {
    if (!dict || !chinese || event.inputType !== "insertText" || !event.data || !/^[a-z0-9 ,.?!]$/i.test(event.data)) return;
    const outcome = press(dict, live.current.state, event.data.toLowerCase(), { chinese, fullPunctuation });
    if (!outcome.handled) return;
    event.preventDefault();
    apply(outcome);
  };
  const beforeInput = useRef(onBeforeInput);
  beforeInput.current = onBeforeInput;
  useEffect(() => {
    // The native event: React's onBeforeInput does not carry inputType.
    const box = editor.current!;
    const listener = (event: InputEvent) => beforeInput.current(event);
    box.addEventListener("beforeinput", listener);
    return () => box.removeEventListener("beforeinput", listener);
  }, []);

  const changeLocale = () => {
    const next = locale === "zh" ? "en" : "zh";
    storeLocale(next);
    setLocale(next);
    onLocale?.(next);
  };

  const holdButton = {
    onPointerDown: () => {
      apply({ next: EMPTY, handled: true });
      voice.start();
    },
    onPointerUp: voice.release,
    onPointerLeave: voice.release,
    onPointerCancel: voice.release,
    onKeyDown: (event: KeyboardEvent) => (event.key === " " || event.key === "Enter") && !event.repeat && voice.start(),
    onKeyUp: (event: KeyboardEvent) => (event.key === " " || event.key === "Enter") && voice.release(),
  };

  return (
    <main className="demo" data-ready={dict ? "" : undefined}>
      <header>
        <img src={`${import.meta.env.BASE_URL}icon.svg`} alt="" width="44" height="44" />
        <div>
          <h1>{text.heading}</h1>
          <p>{text.lead}</p>
        </div>
        <button type="button" className="plain" onClick={changeLocale}>
          {text.switchLocale}
        </button>
      </header>

      <section className="stage" style={cardColors(theme, dark) as CSSProperties}>
        <textarea
          ref={editor}
          data-tour="editor"
          aria-label={text.editorLabel}
          placeholder={text.placeholder}
          value={value}
          rows={4}
          spellCheck={false}
          autoCapitalize="off"
          autoComplete="off"
          autoCorrect="off"
          onChange={(event) => setValue(event.target.value)}
          onKeyDown={onKeyDown}
          onKeyUp={onKeyUp}
          onCompositionStart={() => setHostIme(true)}
        />
        {voiceText && translate && (
          <p className="note" data-tour="committed-voice">
            {text.translated}
          </p>
        )}
        {hostIme && <p className="note warn">{text.hostIme}</p>}
        {!dict && <p className="note">{failed ? text.loadFailed : text.loading}</p>}

        <div className="float">
          {decoded && <Card state={state} decoded={decoded} multi={multi} text={text} onPick={(index) => dict && apply(choose(dict, live.current.state, index))} />}
          <VoicePanel voice={voice} text={text} />
        </div>

        <div className="controls">
          <button type="button" className="hold" {...holdButton}>
            🎙 {text.hold}
            <small>{text.holdHint}</small>
          </button>
          <div className="toolbar" role="toolbar" aria-label={text.product}>
            <span className="brand">{text.product}</span>
            <button type="button" aria-pressed={!chinese} onClick={() => {
              setChinese(!chinese);
              apply({ next: EMPTY, handled: true });
            }}>
              {chinese ? text.chineseMode : text.englishMode}
            </button>
            <button type="button" title={text.punctuation} aria-label={text.punctuation} onClick={() => setFullPunctuation(!fullPunctuation)}>
              {fullPunctuation ? "。，" : ".,"}
            </button>
            <button type="button" data-tour="toolbar-translate" title={text.translateTitle} aria-label={text.translateTitle} aria-pressed={translate} onClick={() => setTranslate(!translate)}>
              {text.translate}
            </button>
          </div>
        </div>
      </section>

      <section className="panels">
        <div>
          <h2>{text.tryTyping}</h2>
          <div className="chips">
            <button type="button" data-tour="sample-nihao" disabled={!dict} onClick={() => typeSample(TYPING_SAMPLES.nihao)}>
              {text.sampleNihao}
            </button>
            <button type="button" data-tour="sample-sentence" disabled={!dict} onClick={() => typeSample(TYPING_SAMPLES.sentence)}>
              {text.sampleSentence}
            </button>
          </div>
          <label className="check">
            <input type="checkbox" checked={multi} onChange={(event) => setMulti(event.target.checked)} /> {text.multi}
          </label>
          <h2>{text.tryVoice}</h2>
          <div className="chips">
            <button type="button" data-tour="sample-agree" onClick={() => playVoice("agree")}>
              {text.sampleAgree}
            </button>
            <button type="button" data-tour="sample-majority" onClick={() => playVoice("majority")}>
              {text.sampleMajority}
            </button>
            <button type="button" data-tour="sample-differ" onClick={() => playVoice("differ")}>
              {text.sampleDiffer}
            </button>
          </div>
        </div>
        <div>
          <h2>{text.theme}</h2>
          <div className="chips">
            {Object.entries(THEMES).map(([id, found]) => (
              <button type="button" key={id} data-tour={`theme-${id}`} aria-pressed={theme === id} onClick={() => setTheme(id)}>
                <i style={{ background: (dark ? found.dark : found.light).accent }} />
                {id === "system" ? text.themeSystem : found.name}
              </button>
            ))}
          </div>
          <div className="chips">
            {([true, false] as const).map((option) => (
              <button type="button" key={String(option)} data-tour={option ? "scheme-dark" : "scheme-light"} aria-pressed={dark === option} onClick={() => setDark(option)}>
                {option ? text.dark : text.light}
              </button>
            ))}
          </div>
          <h2>{text.keys}</h2>
          <dl className="keys">
            {text.keyRows.map(([key, meaning]) => (
              <div key={key}>
                <dt>
                  <kbd>{key}</kbd>
                </dt>
                <dd>{meaning}</dd>
              </div>
            ))}
          </dl>
        </div>
      </section>
      <footer>{text.credit}</footer>
    </main>
  );
}
