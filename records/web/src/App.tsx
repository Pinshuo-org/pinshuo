import { useEffect, useState } from "react";
import { loadSnapshot, type Counts, type Snapshot } from "./api";
import { BarChart, type Series } from "./BarChart";
import { formatCount, formatRate, formatSeconds, formatTime, isActive } from "./format";

const RANGES = [7, 30, 90] as const;
const REFRESH_MS = 30_000;

const OUTPUT_SERIES: Series[] = [
  { key: "pinyin", label: "拼音", color: "--series-pinyin", value: (d) => d.pinyin.chars },
  { key: "speech", label: "语音", color: "--series-speech", value: (d) => d.speech.chars },
];
const INPUT_SERIES: Series[] = [
  { key: "letters", label: "拼音输入的字母", color: "--series-pinyin", value: (d) => d.pinyin.letters },
];
const SPEECH_SERIES: Series[] = [
  { key: "segments", label: "语音段数", color: "--series-speech", value: (d) => d.speech.decisions },
];

type Load = { state: "loading" } | { state: "error"; message: string } | { state: "ok"; data: Snapshot };

export function App() {
  const [range, setRange] = useState<number>(30);
  const [load, setLoad] = useState<Load>({ state: "loading" });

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
          // 刷新失败时保留旧数据,只有第一次就失败才显示错误页。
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

  return (
    <main>
      <header className="top">
        <div>
          <h1>拼说记录中心</h1>
          <p className="sub">每日输入输出统计 · 只有计数,不含输入的文字</p>
        </div>
        <div className="range" role="group" aria-label="统计范围">
          {RANGES.map((n) => (
            <button key={n} type="button" aria-pressed={range === n} onClick={() => setRange(n)}>
              近 {n} 天
            </button>
          ))}
        </div>
      </header>
      {load.state === "loading" && <p role="status">加载中…</p>}
      {load.state === "error" && (
        <p role="alert" className="notice warn">
          读不到统计数据({load.message})。记录中心服务在运行吗?
        </p>
      )}
      {load.state === "ok" && <Dashboard data={load.data} />}
    </main>
  );
}

function Dashboard({ data }: { data: Snapshot }) {
  const { days, summary, status } = data;
  const today = days[days.length - 1];
  const t = summary.totals;
  if (status.decisions === 0) {
    return (
      <p className="notice">
        还没有数据。在 <code>gateway.toml</code> 里写 <code>export_listen</code> 开启导出,并启动收集服务(<code>--profile collector</code>),
        输入几次之后这里就会有统计。
      </p>
    );
  }
  const avgOutput = summary.active_days > 0 ? Math.round(t.output_chars / summary.active_days) : 0;
  return (
    <>
      <section className="tiles" aria-label="概览">
        <Tile label="今日输出" value={today?.output_chars ?? 0} unit="字" note={`拼音 ${formatCount(today?.pinyin.chars ?? 0)} · 语音 ${formatCount(today?.speech.chars ?? 0)}`} />
        <Tile label="今日输入" value={today?.input_letters ?? 0} unit="个字母" note={`语音 ${formatCount(today?.speech_segments ?? 0)} 段`} />
        <Tile label={`近 ${summary.days} 天输出`} value={t.output_chars} unit="字" note={`活跃 ${summary.active_days} 天,日均 ${formatCount(avgOutput)} 字`} />
        <Tile label={`近 ${summary.days} 天输入`} value={t.input_letters} unit="个字母" note={`语音 ${formatCount(t.speech_segments)} 段`} />
        <TextTile label="拼音首选命中率" value={formatRate(t.pinyin.first_choice, t.pinyin.decisions)} note={`选词 ${formatCount(t.pinyin.decisions)} 次,被撤销 ${formatCount(t.pinyin.undone)} 次`} />
        <TextTile
          label="语音人工确认用时"
          value={formatSeconds(t.speech.deliberation_ms_total, t.speech.human_confirm)}
          note={`人工确认 ${formatCount(t.speech.human_confirm)} · 自动 ${formatCount(autoCount(t))} 段`}
        />
      </section>

      <BarChart title="每日输出" unit="字" days={days} series={OUTPUT_SERIES} />
      <div className="pair">
        <BarChart title="每日拼音输入" unit="个字母" days={days} series={INPUT_SERIES} width={360} />
        <BarChart title="每日语音段数" unit="段" days={days} series={SPEECH_SERIES} width={360} />
      </div>

      <section className="pair">
        <Distribution title="拼音候选来源后端" counts={summary.pinyin_sources} empty="没有记到来源(个人词库补入的没有来源)" />
        <Distribution title="语音被选中的引擎" counts={summary.speech_engines} empty="还没有语音决策" />
        <Distribution
          title="语音选定方式"
          counts={{
            人工确认: t.speech.human_confirm,
            各路一致: t.speech.auto_agreed,
            倒计时自动: t.speech.auto_countdown,
            点选通道: t.speech.pick_lane,
            单引擎: t.speech.single_engine,
          }}
          empty="还没有语音决策"
        />
      </section>

      <section aria-labelledby="table-title">
        <h2 id="table-title">按天明细</h2>
        <div className="table-wrap">
          <table>
            <thead>
              <tr>
                <th scope="col">日期</th>
                <th scope="col">输入字母</th>
                <th scope="col">语音段</th>
                <th scope="col">输出字</th>
                <th scope="col">拼音字</th>
                <th scope="col">语音字</th>
                <th scope="col">首选命中</th>
                <th scope="col">撤销</th>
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

      <Footer status={status} />
    </>
  );
}

function autoCount(c: Counts): number {
  const s = c.speech;
  return s.auto_agreed + s.auto_countdown + s.pick_lane + s.single_engine;
}

function Tile(props: { label: string; value: number; unit: string; note: string }) {
  return (
    <div className="tile">
      <div className="tile-label">{props.label}</div>
      <div className="tile-value">
        {formatCount(props.value)}
        <span className="unit">{props.unit}</span>
      </div>
      <div className="tile-note">{props.note}</div>
    </div>
  );
}

function TextTile(props: { label: string; value: string; note: string }) {
  return (
    <div className="tile">
      <div className="tile-label">{props.label}</div>
      <div className="tile-value">{props.value}</div>
      <div className="tile-note">{props.note}</div>
    </div>
  );
}

function Distribution({ title, counts, empty }: { title: string; counts: Record<string, number>; empty: string }) {
  const rows = Object.entries(counts)
    .filter(([, n]) => n > 0)
    .sort((a, b) => b[1] - a[1]);
  const max = rows[0]?.[1] ?? 1;
  return (
    <div className="dist">
      <h2>{title}</h2>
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
              <span className="dist-n">{formatCount(n)}</span>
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
        数据:{formatCount(status.files)} 个文件,{formatCount(status.decisions)} 次决策
        {status.last_ms !== null && <>,最近一次 {formatTime(status.last_ms)}</>}
        。每 30 秒刷新。
      </p>
      {gaps && (
        <p className="notice warn">
          数据有断档:Gateway 重启 {formatCount(status.boot_changes)} 次,缓冲被覆盖 {formatCount(status.gaps)} 次(丢了 {formatCount(status.missed_events)} 条事件),
          这些时段的统计偏低。
        </p>
      )}
      {status.skipped_lines > 0 && <p className="muted">有 {formatCount(status.skipped_lines)} 行读不懂,已跳过。</p>}
    </footer>
  );
}
