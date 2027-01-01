import * as React from "react";
import { cn } from "@/lib/utils";
import { fill, formatPercent, type StatusDesign } from "@/lib/status-page";
import type { ComponentView, StatusView as View } from "@/lib/api-types";
import { useWords, LEVEL_COLOR, LevelIcon, dayName } from "./status-parts";

export function Components({ view, design }: { view: View; design: StatusDesign }) {
  if (!view.groups.length) return null;
  return (
    <section className="sp-components mt-8 flex flex-col gap-5" aria-label="Components">
      {view.groups.map((g, i) => (
        <div key={g.name ?? `ungrouped-${i}`} className="sp-group">
          {g.name && <h2 className="mb-2.5 text-[13px] font-semibold text-[var(--sp-muted)]">{g.name}</h2>}
          <div className="divide-y divide-[var(--sp-line)] overflow-hidden rounded-[var(--sp-radius)] border border-[var(--sp-line)] bg-[var(--sp-surface)]">
            {g.components.map((c) => (
              <ComponentRow key={c.id} c={c} design={design} />
            ))}
          </div>
        </div>
      ))}
    </section>
  );
}

function ComponentRow({ c, design }: { c: ComponentView; design: StatusDesign }) {
  const { w } = useWords();
  // A chart needs some history: with under two hours of checks the average alone says more.
  const series = design.showLatency && c.latencySeries.filter((v) => v !== null).length >= 4;
  return (
    <div className="sp-component p-[var(--sp-pad)]" data-level={c.level}>
      <div className="flex items-start justify-between gap-4">
        <div className="min-w-0">
          <h3 className="text-[15px] font-medium">{c.name}</h3>
          {c.description && <p className="mt-0.5 text-[13px] leading-relaxed text-[var(--sp-muted)]">{c.description}</p>}
        </div>
        <div className="flex flex-none items-center gap-2 text-[13px] font-medium" style={{ color: LEVEL_COLOR[c.level] }}>
          {w[`level.${c.level}`]}
          <LevelIcon level={c.level} className="size-4" />
        </div>
      </div>
      {design.showBars && <Bars c={c} days={design.days} square={design.corners === "square"} />}
      {(design.showBars || design.showUptime || (design.showLatency && !series)) && (
        <div className="mt-2 flex items-center justify-between gap-3 text-[12px] text-[var(--sp-muted)]">
          {design.showBars ? (
            <span>
              <span className="sp-days-full">{fill(w.daysAgo, { days: design.days })}</span>
              <span className="sp-days-short">{fill(w.daysAgo, { days: Math.min(design.days, PHONE_DAYS) })}</span>
            </span>
          ) : (
            <span />
          )}
          <span className="flex items-center gap-3 tabular-nums">
            {design.showUptime && c.monitored && (
              <span>
                {formatPercent(c.uptime)} {w.uptime}
              </span>
            )}
            {design.showLatency && !series && c.latency !== null && <span>{c.latency} ms</span>}
          </span>
          {design.showBars ? <span>{w.today}</span> : <span />}
        </div>
      )}
      {series && <Latency series={c.latencySeries} average={c.latency} />}
    </div>
  );
}

const PHONE_DAYS = 30;

/** Response time over the last day: a line of half-hour averages, gaps where no check answered. */
function Latency({ series, average }: { series: (number | null)[]; average: number | null }) {
  const { w } = useWords();
  const [hover, setHover] = React.useState<number | null>(null);
  const values = series.filter((v): v is number => v !== null);
  const max = Math.max(...values, 1) * 1.15;
  const W = 480;
  const H = 32;
  const x = (i: number) => (i / Math.max(1, series.length - 1)) * W;
  const y = (v: number) => H - (v / max) * H;
  // One line per run of half hours with data, with a soft fill under it. A lone half hour (checks
  // that just started, or a gap on both sides) is a short dash: a line needs two points to show.
  const runs: { x: number; y: number }[][] = [];
  let run: { x: number; y: number }[] = [];
  series.forEach((v, i) => {
    if (v === null) {
      if (run.length) runs.push(run);
      run = [];
      return;
    }
    run.push({ x: x(i), y: y(v) });
  });
  if (run.length) runs.push(run);
  const half = W / Math.max(1, series.length - 1) / 2;
  const lineOf = (r: { x: number; y: number }[]) =>
    r.length === 1
      ? `M${(r[0].x - half).toFixed(1)},${r[0].y.toFixed(1)}L${(r[0].x + half).toFixed(1)},${r[0].y.toFixed(1)}`
      : r.map((p, i) => `${i ? "L" : "M"}${p.x.toFixed(1)},${p.y.toFixed(1)}`).join("");
  const areaOf = (r: { x: number; y: number }[]) => {
    const pts =
      r.length === 1
        ? [
            { x: r[0].x - half, y: r[0].y },
            { x: r[0].x + half, y: r[0].y },
          ]
        : r;
    return `${pts.map((p, i) => `${i ? "L" : "M"}${p.x.toFixed(1)},${p.y.toFixed(1)}`).join("")}L${pts[pts.length - 1].x.toFixed(1)},${H}L${pts[0].x.toFixed(1)},${H}Z`;
  };
  const shown = hover !== null ? series[hover] : null;
  return (
    <div className="sp-latency mt-3">
      <div className="mb-1.5 flex items-baseline justify-between text-[12px] text-[var(--sp-muted)]">
        <span>{w.responseTime}</span>
        <span className="tabular-nums">{shown !== null && shown !== undefined ? `${shown} ms` : average !== null ? `⌀ ${average} ms` : ""}</span>
      </div>
      <svg
        viewBox={`0 0 ${W} ${H}`}
        preserveAspectRatio="none"
        className="block h-8 w-full overflow-visible"
        role="img"
        aria-label={`${w.responseTime}: ${average ?? "—"} ms`}
        onMouseMove={(e) => {
          const r = e.currentTarget.getBoundingClientRect();
          setHover(Math.round(((e.clientX - r.left) / r.width) * (series.length - 1)));
        }}
        onMouseLeave={() => setHover(null)}
      >
        {runs.map((r) => (
          <g key={`${r[0].x}`}>
            <path d={areaOf(r)} fill="var(--sp-accent)" opacity={0.08} />
            <path d={lineOf(r)} fill="none" stroke="var(--sp-accent)" strokeWidth={1.75} vectorEffect="non-scaling-stroke" strokeLinejoin="round" strokeLinecap="round" />
          </g>
        ))}
        {hover !== null && <line x1={x(hover)} x2={x(hover)} y1={0} y2={H} stroke="var(--sp-line)" strokeWidth={1} vectorEffect="non-scaling-stroke" />}
      </svg>
    </div>
  );
}

function Bars({ c, days, square }: { c: ComponentView; days: number; square: boolean }) {
  const { w, locale } = useWords();
  // The bar under the pointer and its center, in pixels from the left of the row.
  const [hover, setHover] = React.useState<{ i: number; x: number } | null>(null);
  const bar = hover === null ? null : c.bars[hover.i];
  const pick = (i: number, el: HTMLElement) => setHover({ i, x: el.offsetLeft + el.offsetWidth / 2 });
  // The keyboard walks the days with the arrows: the bars a narrow screen hides are skipped.
  const shown = (row: HTMLElement) => [...row.children].map((el, i) => ({ el: el as HTMLElement, i })).filter((b) => b.el.offsetWidth > 0);
  const step = (row: HTMLElement, by: number | "first" | "last") => {
    const list = shown(row);
    if (!list.length) return;
    const at = list.findIndex((b) => b.i === hover?.i);
    const to = by === "first" ? 0 : by === "last" || at < 0 ? list.length - 1 : Math.max(0, Math.min(list.length - 1, at + by));
    pick(list[to].i, list[to].el);
  };
  return (
    <div className="relative mt-3">
      <div
        className="sp-bars flex h-8 items-stretch rounded-[3px] outline-none focus-visible:ring-2 focus-visible:ring-[var(--sp-accent)] focus-visible:ring-offset-2 focus-visible:ring-offset-[var(--sp-bg)]"
        style={{ gap: days > 60 ? 2 : 3 }}
        role="slider"
        tabIndex={0}
        aria-label={`${c.name}: ${c.monitored ? `${formatPercent(c.uptime)} uptime over the last ${days} days` : `status over the last ${days} days`}`}
        aria-valuemin={1}
        aria-valuemax={c.bars.length}
        aria-valuenow={(hover?.i ?? c.bars.length - 1) + 1}
        aria-valuetext={
          bar
            ? `${dayName(bar.day, locale)}: ${bar.uptime !== null ? `${formatPercent(bar.uptime)} ${w.uptime}` : bar.level === "unknown" ? w.noData : w[`level.${bar.level}`]}`
            : undefined
        }
        onMouseLeave={() => setHover(null)}
        onFocus={(e) => e.target === e.currentTarget && hover === null && step(e.currentTarget, "last")}
        onBlur={() => setHover(null)}
        onKeyDown={(e) => {
          const by = { ArrowLeft: -1, ArrowRight: 1, Home: "first", End: "last" }[e.key] as number | "first" | "last" | undefined;
          if (by === undefined) return;
          e.preventDefault();
          step(e.currentTarget, by);
        }}
      >
        {c.bars.map((b, i) => (
          <span
            key={b.day}
            className={cn(
              "min-w-[2px] flex-1 transition-opacity",
              square ? "rounded-none" : "rounded-[2px]",
              hover !== null && hover.i !== i && "opacity-60",
              i < c.bars.length - PHONE_DAYS && "sp-old",
            )}
            style={{ background: LEVEL_COLOR[b.level] }}
            onMouseEnter={(e) => pick(i, e.currentTarget)}
            onClick={(e) => pick(i, e.currentTarget)}
          />
        ))}
      </div>
      {bar && hover && (
        <div
          aria-live="polite"
          className="pointer-events-none absolute bottom-full z-10 mb-2 w-max max-w-[260px] -translate-x-1/2 rounded-lg border border-[var(--sp-line)] bg-[var(--sp-surface)] px-3 py-2 text-[12px] shadow-lg"
          style={{ left: `clamp(110px, ${hover.x}px, calc(100% - 110px))` }}
        >
          <p className="font-semibold">{dayName(bar.day, locale)}</p>
          <p className="text-[var(--sp-muted)]">
            {bar.uptime !== null ? `${formatPercent(bar.uptime)} ${w.uptime}` : bar.level === "unknown" ? w.noData : w[`level.${bar.level}`]}
          </p>
          {bar.notes.map((n) => (
            <p key={n.title} className="mt-1.5 flex items-start gap-1.5 text-[var(--sp-fg2)]">
              <span className="mt-[5px] size-1.5 flex-none rounded-full" style={{ background: LEVEL_COLOR[n.level] }} />
              <span>
                {n.title} <span style={{ color: LEVEL_COLOR[n.level] }}>· {w[`level.${n.level}`]}</span>
              </span>
            </p>
          ))}
        </div>
      )}
    </div>
  );
}

/** A date's day in the browser's own zone, as YYYY-MM-DD. */
export function localDay(iso: string) {
  const d = new Date(iso);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
}
