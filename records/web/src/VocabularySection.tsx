import { useEffect, useState } from "react";
import { loadVocabulary, type LangFilter, type VocabPage } from "./api";
import { formatCount } from "./format";

const PAGE_SIZE = 100;
const LANG_OPTIONS: Array<{ value: LangFilter; label: string }> = [
  { value: "all", label: "All" },
  { value: "zh", label: "Chinese" },
  { value: "en", label: "English" },
];

type VocabLoad =
  | { state: "loading" }
  | { state: "error"; message: string }
  | { state: "ok"; page: VocabPage };

export function VocabularySection({ decisions, initialLang = "all" }: { decisions: number; initialLang?: LangFilter }) {
  const [query, setQuery] = useState("");
  const [debouncedQuery, setDebouncedQuery] = useState("");
  const [lang, setLang] = useState<LangFilter>(initialLang);
  const [pageIndex, setPageIndex] = useState(0);
  const [load, setLoad] = useState<VocabLoad>({ state: "loading" });

  useEffect(() => {
    const timer = setTimeout(() => {
      setDebouncedQuery(query);
      setPageIndex(0);
    }, 180);
    return () => clearTimeout(timer);
  }, [query]);

  useEffect(() => {
    const controller = new AbortController();
    loadVocabulary({
      q: debouncedQuery,
      lang,
      limit: PAGE_SIZE,
      offset: pageIndex * PAGE_SIZE,
      signal: controller.signal,
    }).then(
      (page) => setLoad({ state: "ok", page }),
      (error: unknown) => {
        if (controller.signal.aborted) return;
        setLoad((prev) => (prev.state === "ok" ? prev : { state: "error", message: String(error) }));
      },
    );
    return () => controller.abort();
  }, [debouncedQuery, lang, pageIndex, decisions]);

  const data = load.state === "ok" ? load.page : null;
  const totalPages = data ? Math.max(1, Math.ceil(data.matched_words / PAGE_SIZE)) : 1;
  const startRank = pageIndex * PAGE_SIZE + 1;
  const maxCount = data && data.items.length > 0 ? data.items[0]!.count : 1;

  return (
    <section className="vocab-section" aria-labelledby="vocab-title">
      <div className="vocab-head">
        <div>
          <h2 id="vocab-title">All-time vocabulary stats</h2>
          <p className="muted">
            {data
              ? `No time limit, covers all undeleted data · ${formatCount(data.total_words)} words, ${formatCount(data.total_occurrences)} occurrences in total`
              : "No time limit, covers all undeleted data · shows the top 100 first, with search and paging through all words"}
          </p>
        </div>
        <div className="vocab-controls">
          <input
            type="search"
            className="vocab-search"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Search words..."
            aria-label="Search words"
          />
          <div className="range" role="group" aria-label="Language filter">
            {LANG_OPTIONS.map((opt) => (
              <button
                key={opt.value}
                type="button"
                aria-pressed={lang === opt.value}
                onClick={() => {
                  setLang(opt.value);
                  setPageIndex(0);
                }}
              >
                {opt.label}
              </button>
            ))}
          </div>
        </div>
      </div>

      {load.state === "error" && (
        <p role="alert" className="notice error">
          <span>Failed to load vocabulary stats ({load.message}).</span>
        </p>
      )}

      {data && data.items.length === 0 ? (
        <p className="muted vocab-empty">
          {debouncedQuery.trim() || lang !== "all" ? "No matching words." : "No words to count yet (single characters and undone content are not counted)."}
        </p>
      ) : (
        data && (
          <>
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th scope="col">Rank</th>
                    <th scope="col">Word</th>
                    <th scope="col">Language</th>
                    <th scope="col">Count</th>
                    <th scope="col">Pinyin</th>
                    <th scope="col">Speech</th>
                  </tr>
                </thead>
                <tbody>
                  {data.items.map((item, idx) => {
                    const pct = data.total_occurrences > 0 ? (item.count / data.total_occurrences) * 100 : 0;
                    return (
                      <tr key={item.word}>
                        <td className="vocab-rank">{formatCount(startRank + idx)}</td>
                        <th scope="row">{item.word}</th>
                        <td>
                          <span className={`lang-tag lang-tag--${item.lang}`}>
                            {item.lang === "zh" ? "Chinese" : "English"}
                          </span>
                        </td>
                        <td>
                          <span className="vocab-freq">
                            <span className="vocab-bar" aria-hidden="true">
                              <i style={{ width: `${(item.count / maxCount) * 100}%` }} />
                            </span>
                            <span>{formatCount(item.count)}</span>
                            <span className="dist-pct">{pct >= 0.1 ? `${pct.toFixed(1)}%` : "<0.1%"}</span>
                          </span>
                        </td>
                        <td>{formatCount(item.pinyin)}</td>
                        <td>{formatCount(item.speech)}</td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
            <div className="vocab-pager">
              <span className="muted">
                Items {formatCount(startRank)}–{formatCount(startRank + data.items.length - 1)} of{" "}
                {formatCount(data.matched_words)} items
              </span>
              <div className="vocab-pager-btns">
                <button
                  type="button"
                  disabled={pageIndex === 0}
                  onClick={() => setPageIndex((p) => Math.max(0, p - 1))}
                >
                  Previous
                </button>
                <span className="muted">
                  Page {pageIndex + 1} / {totalPages}
                </span>
                <button
                  type="button"
                  disabled={pageIndex + 1 >= totalPages}
                  onClick={() => setPageIndex((p) => p + 1)}
                >
                  Next
                </button>
              </div>
            </div>
          </>
        )
      )}
    </section>
  );
}
