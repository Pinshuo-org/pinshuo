import type { ReactNode } from "react";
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
type Tone = "cobalt" | "berry" | "indigo" | "amber" | "mint" | "tangerine";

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
        <div className="brand-row">
          <div className="brand-mark" aria-hidden="true">
            <LabFlaskIcon />
          </div>
          <div>
            <h1>拼说记录中心</h1>
            <p className="sub">每日输入输出统计 · 只有计数,不含输入的文字</p>
          </div>
        </div>
        <div className="top-actions">
          {load.state === "ok" && (
            <span className="live-pill" aria-label="实时统计状态">
              <span className="live-dot" aria-hidden="true" />
              {formatCount(load.data.status.decisions)} 次决策
            </span>
          )}
          <div className="range" role="group" aria-label="统计范围">
            {RANGES.map((n) => (
              <button key={n} type="button" aria-pressed={range === n} onClick={() => setRange(n)}>
                近 {n} 天
              </button>
            ))}
          </div>
        </div>
      </header>
      {load.state === "loading" && (
        <p role="status" className="loading-card">
          <PulseIcon />
          正在读取事件统计…
        </p>
      )}
      {load.state === "error" && (
        <p role="alert" className="notice error">
          <AlertIcon />
          <span>读不到统计数据({load.message})。记录中心服务在运行吗?</span>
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
        <InfoIcon />
        <span>
          还没有数据。在 <code>gateway.toml</code> 里写 <code>export_listen</code> 开启导出,并启动收集服务(<code>--profile collector</code>),
          输入几次之后这里就会有统计。
        </span>
      </p>
    );
  }
  const avgOutput = summary.active_days > 0 ? Math.round(t.output_chars / summary.active_days) : 0;
  return (
    <>
      <section className="tiles" aria-label="概览">
        <Tile
          label="今日输出"
          badge="今日 · 输出"
          tone="cobalt"
          focus
          icon={<SparkIcon />}
          value={today?.output_chars ?? 0}
          unit="字"
          note={`拼音 ${formatCount(today?.pinyin.chars ?? 0)} · 语音 ${formatCount(today?.speech.chars ?? 0)}`}
        />
        <Tile
          label="今日输入"
          badge="今日 · 输入"
          tone="berry"
          focus
          icon={<PulseIcon />}
          value={today?.input_letters ?? 0}
          unit="个字母"
          note={`语音 ${formatCount(today?.speech_segments ?? 0)} 段`}
        />
        <Tile
          label={`近 ${summary.days} 天输出`}
          badge="周期 · 输出"
          tone="indigo"
          icon={<LayersIcon />}
          value={t.output_chars}
          unit="字"
          note={`活跃 ${summary.active_days} 天,日均 ${formatCount(avgOutput)} 字`}
        />
        <Tile
          label={`近 ${summary.days} 天输入`}
          badge="周期 · 输入"
          tone="amber"
          icon={<KeyboardIcon />}
          value={t.input_letters}
          unit="个字母"
          note={`语音 ${formatCount(t.speech_segments)} 段`}
        />
        <TextTile
          label="拼音首选命中率"
          badge="拼音 · 准确率"
          tone="mint"
          icon={<TargetIcon />}
          value={formatRate(t.pinyin.first_choice, t.pinyin.decisions)}
          note={`选词 ${formatCount(t.pinyin.decisions)} 次,被撤销 ${formatCount(t.pinyin.undone)} 次`}
        />
        <TextTile
          label="语音人工确认用时"
          badge="语音 · 确认"
          tone="tangerine"
          icon={<ClockIcon />}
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
        <Distribution
          title="拼音候选来源后端"
          tone="cobalt"
          badge="拼音引擎"
          counts={summary.pinyin_sources}
          empty="没有记到来源(个人词库补入的没有来源)"
        />
        <Distribution
          title="语音被选中的引擎"
          tone="tangerine"
          badge="语音引擎"
          counts={summary.speech_engines}
          empty="还没有语音决策"
        />
        <Distribution
          title="语音选定方式"
          tone="mint"
          badge="交互方式"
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

      <section className="table-section" aria-labelledby="table-title">
        <h2 id="table-title">按天明细</h2>
        <div className="table-wrap">
          <table>
            <thead>
              <tr>
                <th scope="col">日期</th>
                <th scope="col">输入字母</th>
                <th scope="col">语音段</th>
                <th scope="col">输出字</th>
                <th scope="col">
                  <span className="col-dot" style={{ background: "var(--series-pinyin)" }} aria-hidden="true" />
                  拼音字
                </th>
                <th scope="col">
                  <span className="col-dot" style={{ background: "var(--series-speech)" }} aria-hidden="true" />
                  语音字
                </th>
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

function Tile(props: {
  label: string;
  badge: string;
  tone: Tone;
  focus?: boolean;
  icon: ReactNode;
  value: number;
  unit: string;
  note: string;
}) {
  return (
    <div className={`tile tone-${props.tone}${props.focus ? " tile--focus" : ""}`}>
      <div className="tile-head">
        <div className="tile-label">{props.label}</div>
        <span className="lab-badge">
          {props.icon}
          {props.badge}
        </span>
      </div>
      <div className="tile-value">
        {formatCount(props.value)}
        <span className="unit">{props.unit}</span>
      </div>
      <div className="tile-note">{props.note}</div>
    </div>
  );
}

function TextTile(props: {
  label: string;
  badge: string;
  tone: Tone;
  icon: ReactNode;
  value: string;
  note: string;
}) {
  return (
    <div className={`tile tone-${props.tone}`}>
      <div className="tile-head">
        <div className="tile-label">{props.label}</div>
        <span className="lab-badge">
          {props.icon}
          {props.badge}
        </span>
      </div>
      <div className="tile-value">{props.value}</div>
      <div className="tile-note">{props.note}</div>
    </div>
  );
}

function Distribution({
  title,
  tone,
  badge,
  counts,
  empty,
}: {
  title: string;
  tone: "cobalt" | "tangerine" | "mint";
  badge: string;
  counts: Record<string, number>;
  empty: string;
}) {
  const rows = Object.entries(counts)
    .filter(([, n]) => n > 0)
    .sort((a, b) => b[1] - a[1]);
  const max = rows[0]?.[1] ?? 1;
  const total = rows.reduce((acc, [, n]) => acc + n, 0);
  return (
    <div className={`dist dist--${tone} tone-${tone}`}>
      <div className="dist-head">
        <h2>{title}</h2>
        <span className="lab-badge">{badge}</span>
      </div>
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
              <span className="dist-n">
                {formatCount(n)}
                <span className="dist-pct">{total > 0 ? `${Math.round((n / total) * 100)}%` : ""}</span>
              </span>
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
          <AlertIcon />
          <span>
            数据有断档:Gateway 重启 {formatCount(status.boot_changes)} 次,缓冲被覆盖 {formatCount(status.gaps)} 次(丢了 {formatCount(status.missed_events)} 条事件),
            这些时段的统计偏低。
          </span>
        </p>
      )}
      {status.skipped_lines > 0 && <p className="muted">有 {formatCount(status.skipped_lines)} 行读不懂,已跳过。</p>}
    </footer>
  );
}

function LabFlaskIcon() {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <path d="M9 3h6M10 3v5l-5.2 8.7A2 2 0 0 0 6.5 20h11a2 2 0 0 0 1.7-3.3L14 8V3" />
      <path d="M7.5 14h9" />
    </svg>
  );
}

function SparkIcon() {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M12 3v4M12 17v4M4.9 7l3.5 2M15.6 15l3.5 2M4.9 17l3.5-2M15.6 9l3.5-2" />
    </svg>
  );
}

function PulseIcon() {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M3 12h4l3-7 4 14 3-7h4" />
    </svg>
  );
}

function LayersIcon() {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="m12 3 8 4.5-8 4.5-8-4.5L12 3Z" />
      <path d="m4 12 8 4.5 8-4.5" />
      <path d="m4 16.5 8 4.5 8-4.5" />
    </svg>
  );
}

function KeyboardIcon() {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <rect x="3" y="6" width="18" height="12" rx="2" />
      <path d="M7 10h.01M11 10h.01M15 10h.01M7 14h10" />
    </svg>
  );
}

function TargetIcon() {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <circle cx="12" cy="12" r="8" />
      <circle cx="12" cy="12" r="3" />
    </svg>
  );
}

function ClockIcon() {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <circle cx="12" cy="12" r="9" />
      <path d="M12 7v5l3 2" />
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
