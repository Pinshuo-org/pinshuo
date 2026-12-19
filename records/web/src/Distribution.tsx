import { formatCount } from "./format";

/** A ranked list of names with proportional bars and shares. Zero counts are left out. */
export function Distribution({
  title,
  tone,
  badge,
  counts,
  empty,
  ordered = false,
}: {
  title: string;
  tone: "cobalt" | "tangerine" | "mint";
  badge: string;
  counts: Record<string, number>;
  empty: string;
  /** Keep the order of `counts` instead of sorting by size (for buckets that have a natural order). */
  ordered?: boolean;
}) {
  const rows = Object.entries(counts).filter(([, n]) => n > 0);
  if (!ordered) rows.sort((a, b) => b[1] - a[1]);
  const max = rows.reduce((m, [, n]) => Math.max(m, n), 1);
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
