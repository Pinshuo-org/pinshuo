import { useEffect, useState } from "react";
import { loadVocabulary, type LangFilter, type VocabPage } from "./api";
import { formatCount } from "./format";
import { useI18n, type MessageKey } from "./i18n";

const PAGE_SIZE = 100;
const LANG_OPTIONS: Array<{ value: LangFilter; labelKey: MessageKey }> = [
  { value: "all", labelKey: "vocab.lang.all" },
  { value: "zh", labelKey: "vocab.lang.zh" },
  { value: "en", labelKey: "vocab.lang.en" },
];

type VocabLoad =
  | { state: "loading" }
  | { state: "error"; message: string }
  | { state: "ok"; page: VocabPage };

export function VocabularySection({ decisions, initialLang = "all" }: { decisions: number; initialLang?: LangFilter }) {
  const { t } = useI18n();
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
          <h2 id="vocab-title">{t("vocab.title")}</h2>
          <p className="muted">
            {data
              ? t("vocab.summary", { words: formatCount(data.total_words), occurrences: formatCount(data.total_occurrences) })
              : t("vocab.summaryLoading")}
          </p>
        </div>
        <div className="vocab-controls">
          <input
            type="search"
            className="vocab-search"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder={t("vocab.search.placeholder")}
            aria-label={t("vocab.search.label")}
          />
          <div className="range" role="group" aria-label={t("vocab.filter")}>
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
                {t(opt.labelKey)}
              </button>
            ))}
          </div>
        </div>
      </div>

      {load.state === "error" && (
        <p role="alert" className="notice error">
          <span>{t("vocab.error", { message: load.message })}</span>
        </p>
      )}

      {data && data.items.length === 0 ? (
        <p className="muted vocab-empty">
          {debouncedQuery.trim() || lang !== "all" ? t("vocab.noMatch") : t("vocab.noWords")}
        </p>
      ) : (
        data && (
          <>
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th scope="col">{t("col.rank")}</th>
                    <th scope="col">{t("col.word")}</th>
                    <th scope="col">{t("col.language")}</th>
                    <th scope="col">{t("col.count")}</th>
                    <th scope="col">{t("col.pinyin")}</th>
                    <th scope="col">{t("col.speech")}</th>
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
                            {item.lang === "zh" ? t("vocab.lang.zh") : t("vocab.lang.en")}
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
                {t("vocab.items", {
                  from: formatCount(startRank),
                  to: formatCount(startRank + data.items.length - 1),
                  total: formatCount(data.matched_words),
                })}
              </span>
              <div className="vocab-pager-btns">
                <button
                  type="button"
                  disabled={pageIndex === 0}
                  onClick={() => setPageIndex((p) => Math.max(0, p - 1))}
                >
                  {t("vocab.prev")}
                </button>
                <span className="muted">
                  {t("vocab.page", { page: pageIndex + 1, pages: totalPages })}
                </span>
                <button
                  type="button"
                  disabled={pageIndex + 1 >= totalPages}
                  onClick={() => setPageIndex((p) => p + 1)}
                >
                  {t("vocab.next")}
                </button>
              </div>
            </div>
          </>
        )
      )}
    </section>
  );
}
