"use client";

import * as React from "react";
import { useRouter } from "next/navigation";
import { Bell, CircleAlert, CircleCheck, CircleDashed, CircleX, Rss, TriangleAlert, Wrench, X } from "lucide-react";
import { cn } from "@/lib/utils";
import { cleanCss, fill, formatPercent, type Labels, labelsOf, type StatusDesign, type StatusLevel } from "@/lib/status-page";
import type { ComponentView, NoticeView, StatusView as View } from "@/server/status-pages/data";

/* Theme tokens of the page itself: it never takes the dashboard's colors. */
const LIGHT = `--sp-bg:#f6f7f9;--sp-surface:#ffffff;--sp-sunken:#eef0f3;--sp-fg:#14161a;--sp-fg2:#3b3f46;--sp-muted:#6b7079;--sp-line:rgb(20 22 26/.09);--sp-ok:#1a9a52;--sp-warn:#c47a00;--sp-orange:#e0601b;--sp-bad:#d9342b;--sp-maint:#2f6fdb;--sp-idle:#cfd3da;color-scheme:light;`;
const DARK = `--sp-bg:#0c0d10;--sp-surface:#15171b;--sp-sunken:#1c1f24;--sp-fg:#f2f3f5;--sp-fg2:#c9ccd2;--sp-muted:#8b9099;--sp-line:rgb(255 255 255/.08);--sp-ok:#2fbf6c;--sp-warn:#e2a03a;--sp-orange:#f07a3a;--sp-bad:#f0564c;--sp-maint:#5b8ff0;--sp-idle:#30343b;color-scheme:dark;`;

function themeCss(accent: string | null) {
  // Text on accent buttons: white on a chosen color, the page's background on the default (its text color).
  const a = accent ? `--sp-accent:${accent};--sp-accent-fg:#fff;` : "--sp-accent:var(--sp-fg);--sp-accent-fg:var(--sp-bg);";
  return [
    `.sp{${LIGHT}${a}}`,
    `.sp[data-theme-mode="dark"]{${DARK}}`,
    `@media (prefers-color-scheme: dark){.sp[data-theme-mode="auto"]{${DARK}}}`,
    `.sp .sp-dark-only{display:none}`,
    // A phone fits about 30 bars: older days give way, and the caption says so.
    `.sp .sp-component{container-type:inline-size}.sp .sp-days-short{display:none}`,
    `@container (max-width: 480px){.sp .sp-old{display:none}.sp .sp-days-full{display:none}.sp .sp-days-short{display:inline}}`,
    `.sp[data-theme-mode="dark"] .sp-dark-only{display:inline-block}.sp[data-theme-mode="dark"] .sp-light-only{display:none}`,
    `@media (prefers-color-scheme: dark){.sp[data-theme-mode="auto"] .sp-dark-only{display:inline-block}.sp[data-theme-mode="auto"] .sp-light-only{display:none}}`,
  ].join("\n");
}

const FONTS: Record<StatusDesign["font"], string> = {
  sans: "var(--font-body), ui-sans-serif, system-ui, sans-serif",
  serif: '"Iowan Old Style", "Charter", "Source Serif Pro", Georgia, ui-serif, serif',
  mono: "var(--font-code), ui-monospace, SFMono-Regular, Menlo, monospace",
};

const LEVEL_COLOR: Record<StatusLevel, string> = {
  operational: "var(--sp-ok)",
  maintenance: "var(--sp-maint)",
  degraded: "var(--sp-warn)",
  partial: "var(--sp-orange)",
  major: "var(--sp-bad)",
  unknown: "var(--sp-idle)",
};

function LevelIcon({ level, className }: { level: StatusLevel; className?: string }) {
  const Icon = { operational: CircleCheck, maintenance: Wrench, degraded: TriangleAlert, partial: CircleAlert, major: CircleX, unknown: CircleDashed }[level];
  return <Icon className={className} style={{ color: LEVEL_COLOR[level] }} aria-hidden />;
}

/** The page's words and language, for every part below. */
const Words = React.createContext<{ w: Labels; locale: string | undefined }>({ w: labelsOf({ labels: {} }), locale: undefined });
const useWords = () => React.useContext(Words);

/** A locale the browser knows, else none (the visitor's own). */
function safeLocale(locale: string | null) {
  if (!locale) return undefined;
  try {
    return Intl.DateTimeFormat.supportedLocalesOf([locale]).length ? locale : undefined;
  } catch {
    return undefined;
  }
}

/** Times in the visitor's own zone. The server renders UTC; the browser swaps in local time. */
function LocalTime({ iso, withDate = true }: { iso: string; withDate?: boolean }) {
  const { locale } = useWords();
  const [text, setText] = React.useState<string | null>(null);
  React.useEffect(() => {
    const d = new Date(iso);
    setText(
      withDate
        ? d.toLocaleString(locale, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" })
        : d.toLocaleTimeString(locale, { hour: "2-digit", minute: "2-digit" }),
    );
  }, [iso, withDate, locale]);
  const utc = new Date(iso);
  const fallback = `${withDate ? `${utc.toLocaleDateString("en-US", { month: "short", day: "numeric", timeZone: "UTC" })}, ` : ""}${utc.toISOString().slice(11, 16)} UTC`;
  return <time dateTime={iso}>{text ?? fallback}</time>;
}

// A fixed locale when none is set: this renders on the server and in the browser, which may differ.
const dayName = (day: string, locale: string | undefined) =>
  new Date(`${day}T00:00:00Z`).toLocaleDateString(locale ?? "en-US", { weekday: "short", month: "short", day: "numeric", year: "numeric", timeZone: "UTC" });

function duration(fromIso: string, toIso: string | null) {
  const ms = (toIso ? Date.parse(toIso) : Date.now()) - Date.parse(fromIso);
  const m = Math.max(1, Math.round(ms / 60_000));
  if (m < 60) return `${m} min`;
  const h = m / 60;
  return h < 48 ? `${h.toFixed(h < 10 ? 1 : 0)} h` : `${Math.round(h / 24)} days`;
}

export type StatusViewProps = {
  view: View;
  design: StatusDesign;
  /** Path the page's own links start with: "" on its own domain, /status/<slug> on the dashboard's. */
  base: string;
  /** Refresh every minute (the public page; not the editor's preview). */
  live?: boolean;
  /** Shown above everything, like "Draft: only members see this page". */
  note?: string | null;
  /** The footer credit: the product's name, and a link only for the default one. */
  poweredBy: { name: string; url: string | null };
  /** Ways to subscribe the page offers; null shows no Subscribe button. */
  subscribe?: SubscribeOptions | null;
};

export type SubscribeOptions = { email: boolean; slack: boolean; discord: boolean; webhook: boolean; rss: boolean; components: boolean };

export function StatusView({ view, design, base, live, note, poweredBy, subscribe }: StatusViewProps) {
  const router = useRouter();
  React.useEffect(() => {
    if (!live) return;
    const t = setInterval(() => router.refresh(), 60_000);
    return () => clearInterval(t);
  }, [live, router]);

  const radius = design.corners === "square" ? "0px" : "14px";
  const pad = design.density === "compact" ? "14px" : "20px";
  const css = cleanCss(design.css);
  const words = React.useMemo(() => ({ w: labelsOf(design), locale: safeLocale(design.locale) }), [design]);

  return (
    <Words.Provider value={words}>
      <div
        className="sp min-h-full bg-[var(--sp-bg)] text-[var(--sp-fg)] antialiased"
        data-theme-mode={design.theme}
        lang={words.locale}
        style={{ fontFamily: FONTS[design.font], ["--sp-radius" as string]: radius, ["--sp-pad" as string]: pad }}
      >
        <style>{themeCss(design.accent)}</style>
        {css && <style>{css}</style>}
        {note && <div className="sp-note bg-[var(--sp-maint)] px-4 py-2 text-center text-[13px] font-medium text-white">{note}</div>}
        <div className={cn("mx-auto w-full max-w-[760px] px-4 sm:px-6", design.density === "compact" ? "py-8" : "py-12")}>
          <Header view={view} design={design} base={base} live={!!live} subscribe={subscribe ?? null} />
          {design.announcement?.text && (
            <div
              className="sp-announcement mt-6 rounded-[var(--sp-radius)] border px-4 py-3 text-[14px] leading-relaxed"
              style={{
                borderColor: design.announcement.tone === "warn" ? "color-mix(in srgb, var(--sp-warn) 35%, transparent)" : "var(--sp-line)",
                background: design.announcement.tone === "warn" ? "color-mix(in srgb, var(--sp-warn) 10%, var(--sp-surface))" : "var(--sp-surface)",
              }}
            >
              {design.announcement.text}
            </div>
          )}
          <Overall view={view} />
          {view.active.length > 0 && (
            <section className="sp-active mt-6 flex flex-col gap-3" aria-label="Ongoing">
              {view.active.map((n) => (
                <NoticeCard key={n.id} notice={n} open />
              ))}
            </section>
          )}
          {view.upcoming.length > 0 && (
            <section className="sp-upcoming mt-6 flex flex-col gap-3" aria-label="Planned maintenance">
              <h2 className="text-[13px] font-semibold text-[var(--sp-muted)]">{words.w.planned}</h2>
              {view.upcoming.map((n) => (
                <NoticeCard key={n.id} notice={n} open />
              ))}
            </section>
          )}
          <Components view={view} design={design} />
          {design.historyDays > 0 && <History view={view} days={design.historyDays} />}
          <Footer design={design} base={base} poweredBy={poweredBy} rss={subscribe?.rss !== false} />
        </div>
      </div>
    </Words.Provider>
  );
}

function Header({ view, design, base, live, subscribe }: { view: View; design: StatusDesign; base: string; live: boolean; subscribe: SubscribeOptions | null }) {
  const { w } = useWords();
  const [open, setOpen] = React.useState(false);
  const offers = !!subscribe && (subscribe.email || subscribe.slack || subscribe.discord || subscribe.webhook || subscribe.rss);
  const logo = view.logoUrl && (
    <>
      <img src={view.logoUrl} alt={design.showName ? "" : view.name} className={cn("sp-logo h-9 w-auto max-w-[220px] object-contain", view.logoDarkUrl && "sp-light-only")} />
      {view.logoDarkUrl && <img src={view.logoDarkUrl} alt={design.showName ? "" : view.name} className="sp-logo sp-dark-only h-9 w-auto max-w-[220px] object-contain" />}
    </>
  );
  const brand = (
    <span className="flex min-w-0 items-center gap-3">
      {logo}
      {(design.showName || !view.logoUrl) && <span className="sp-name truncate text-[19px] font-semibold tracking-tight">{view.name}</span>}
    </span>
  );
  return (
    <header className="sp-header flex flex-wrap items-center justify-between gap-x-6 gap-y-3">
      {design.website ? (
        <a href={design.website} className="min-w-0 rounded-md outline-offset-4" rel="noopener">
          {brand}
        </a>
      ) : (
        brand
      )}
      {(design.links.length > 0 || offers) && (
        <nav className="sp-links flex flex-wrap items-center gap-x-5 gap-y-2 text-[14px]">
          {design.links.map((l) => (
            <a
              key={`${l.label}-${l.url}`}
              href={l.url}
              className="font-medium text-[var(--sp-fg2)] underline-offset-4 hover:text-[var(--sp-accent)] hover:underline"
              rel="noopener"
            >
              {l.label}
            </a>
          ))}
          {offers && (
            <button
              type="button"
              onClick={() => setOpen(true)}
              className="sp-subscribe inline-flex h-9 items-center gap-2 rounded-[min(var(--sp-radius),10px)] border border-[var(--sp-line)] bg-[var(--sp-surface)] px-3.5 text-[13px] font-semibold text-[var(--sp-fg)] transition-colors hover:border-[var(--sp-accent)]"
            >
              <Bell className="size-3.5" /> {w["sub.button"]}
            </button>
          )}
        </nav>
      )}
      {open && subscribe && <SubscribeDialog view={view} base={base} live={live} options={subscribe} onClose={() => setOpen(false)} />}
      {design.description && <p className="sp-description w-full text-[15px] leading-relaxed text-[var(--sp-muted)]">{design.description}</p>}
    </header>
  );
}

function Overall({ view }: { view: View }) {
  const { w } = useWords();
  const color = LEVEL_COLOR[view.overall];
  return (
    <section
      className="sp-overall mt-8 flex items-center gap-4 rounded-[var(--sp-radius)] border p-[var(--sp-pad)]"
      style={{ borderColor: `color-mix(in srgb, ${color} 30%, transparent)`, background: `color-mix(in srgb, ${color} 9%, var(--sp-surface))` }}
      data-level={view.overall}
    >
      <span className="relative flex size-10 flex-none items-center justify-center rounded-full" style={{ background: `color-mix(in srgb, ${color} 16%, transparent)` }}>
        {view.overall !== "operational" && view.overall !== "unknown" && (
          <span className="absolute inset-0 animate-ping rounded-full opacity-30 motion-reduce:hidden" style={{ background: color }} />
        )}
        <LevelIcon level={view.overall} className="relative size-6" />
      </span>
      <div className="min-w-0">
        <h1 className="text-[20px] leading-tight font-semibold tracking-tight">{w[`overall.${view.overall}`]}</h1>
        <p className="mt-0.5 text-[13px] text-[var(--sp-muted)]">
          {w.updated} <LocalTime iso={view.generatedAt} withDate={false} />
        </p>
      </div>
    </section>
  );
}

function NoticeCard({ notice, open }: { notice: NoticeView; open?: boolean }) {
  const { w } = useWords();
  const level: StatusLevel =
    notice.kind === "maintenance" ? "maintenance" : notice.done ? "operational" : notice.impact === "minor" ? "degraded" : notice.impact === "major" ? "partial" : "major";
  return (
    <article className="sp-notice overflow-hidden rounded-[var(--sp-radius)] border border-[var(--sp-line)] bg-[var(--sp-surface)]" data-kind={notice.kind}>
      <div className="flex items-start gap-3 p-[var(--sp-pad)]" style={open ? { boxShadow: `inset 3px 0 0 ${LEVEL_COLOR[level]}` } : undefined}>
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-baseline gap-x-2.5 gap-y-1">
            <h3 className="text-[15px] font-semibold">{notice.title}</h3>
            <span className="text-[12px] font-medium" style={{ color: LEVEL_COLOR[level] }}>
              {notice.state}
            </span>
          </div>
          <p className="mt-1 text-[13px] text-[var(--sp-muted)]">
            {notice.kind === "maintenance" && notice.startsAt ? (
              <>
                <LocalTime iso={notice.startsAt} />
                {notice.endsAt && (
                  <>
                    {" "}
                    – <LocalTime iso={notice.endsAt} />
                  </>
                )}
              </>
            ) : notice.startsAt ? (
              <>
                {w.started} <LocalTime iso={notice.startsAt} />
                {notice.resolvedAt ? ` · ${w.lasted} ${duration(notice.startsAt, notice.resolvedAt)}` : ""}
              </>
            ) : null}
            {notice.components.length > 0 && <> · {notice.components.join(", ")}</>}
          </p>
          {notice.updates.length > 0 && (
            <ol className="sp-updates mt-3 flex flex-col gap-3 border-l border-[var(--sp-line)] pl-4">
              {notice.updates.map((u) => (
                <li key={`${u.at}-${u.state}`} className="relative">
                  <span className="absolute top-[7px] -left-[20.5px] size-2 rounded-full border-2 border-[var(--sp-surface)] bg-[var(--sp-muted)]" />
                  <p className="text-[14px] leading-relaxed whitespace-pre-line text-[var(--sp-fg2)]">
                    <span className="font-semibold text-[var(--sp-fg)]">{u.state}</span> — {u.body}
                  </p>
                  <p className="mt-0.5 text-[12px] text-[var(--sp-muted)]">
                    <LocalTime iso={u.at} />
                  </p>
                </li>
              ))}
            </ol>
          )}
          {notice.postmortem && (
            <details className="sp-postmortem group mt-3 rounded-lg border border-[var(--sp-line)] bg-[var(--sp-sunken)]/50 px-3 py-2">
              <summary className="cursor-pointer text-[13px] font-semibold text-[var(--sp-fg)] marker:text-[var(--sp-muted)]">{w.postmortem}</summary>
              <p className="mt-2 text-[14px] leading-relaxed whitespace-pre-line text-[var(--sp-fg2)]">{notice.postmortem}</p>
            </details>
          )}
        </div>
      </div>
    </article>
  );
}

function Components({ view, design }: { view: View; design: StatusDesign }) {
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
function localDay(iso: string) {
  const d = new Date(iso);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
}

function History({ view, days }: { view: View; days: number }) {
  const { w, locale } = useWords();
  // The server groups by UTC day; the browser regroups by the visitor's own day after loading,
  // so an incident at 01:44 local time is not listed under the day before.
  const [groups, setGroups] = React.useState(view.history);
  React.useEffect(() => {
    const byDay = new Map<string, View["history"][number]["notices"]>();
    for (const n of view.history.flatMap((d) => d.notices)) {
      const day = n.startsAt ? localDay(n.startsAt) : "";
      byDay.set(day, [...(byDay.get(day) ?? []), n]);
    }
    setGroups([...byDay].sort(([a], [b]) => b.localeCompare(a)).map(([day, notices]) => ({ day, notices })));
  }, [view.history]);
  return (
    <section className="sp-history mt-10" aria-label="Past incidents">
      <h2 className="text-[17px] font-semibold tracking-tight">{w.past}</h2>
      {view.history.length === 0 ? (
        <p className="mt-3 text-[14px] text-[var(--sp-muted)]">{fill(w.noIncidents, { days })}</p>
      ) : (
        <div className="mt-4 flex flex-col gap-6">
          {groups.map((d) => (
            <div key={d.day}>
              <h3 className="border-b border-[var(--sp-line)] pb-2 text-[13px] font-semibold text-[var(--sp-fg2)]">{dayName(d.day, locale)}</h3>
              <div className="mt-3 flex flex-col gap-3">
                {d.notices.map((n) => (
                  <NoticeCard key={n.id} notice={n} />
                ))}
              </div>
            </div>
          ))}
        </div>
      )}
    </section>
  );
}

function Footer({ design, base, poweredBy, rss }: { design: StatusDesign; base: string; poweredBy: StatusViewProps["poweredBy"]; rss: boolean }) {
  const { w } = useWords();
  return (
    <footer className="sp-footer mt-12 flex flex-wrap items-center justify-between gap-3 border-t border-[var(--sp-line)] pt-5 text-[13px] text-[var(--sp-muted)]">
      <span className="whitespace-pre-line">{design.footer}</span>
      <span className="flex items-center gap-4">
        {rss && (
          <a href={`${base}/feed.xml`} className="inline-flex items-center gap-1.5 hover:text-[var(--sp-accent)]">
            <Rss className="size-3.5" /> {w.subscribe}
          </a>
        )}
        {!design.hideBadge &&
          (poweredBy.url ? (
            <a href={poweredBy.url} className="hover:text-[var(--sp-accent)]" rel="noopener">
              {w.poweredBy} {poweredBy.name}
            </a>
          ) : (
            <span>
              {w.poweredBy} {poweredBy.name}
            </span>
          ))}
      </span>
    </footer>
  );
}

type Way = "email" | "slack" | "discord" | "webhook" | "rss";

const PLACEHOLDER: Record<Exclude<Way, "rss">, string> = {
  email: "you@example.com",
  slack: "https://hooks.slack.com/services/…",
  discord: "https://discord.com/api/webhooks/…",
  webhook: "https://example.com/hooks/status",
};

/** The Subscribe dialog: one tab per way the page offers. */
function SubscribeDialog({ view, base, live, options, onClose }: { view: View; base: string; live: boolean; options: SubscribeOptions; onClose: () => void }) {
  const { w } = useWords();
  const ways = (["email", "slack", "discord", "webhook", "rss"] as const).filter((k) => options[k]);
  const [way, setWay] = React.useState<Way>(ways[0] ?? "rss");
  const [target, setTarget] = React.useState("");
  const [picked, setPicked] = React.useState<string[]>([]);
  const [state, setState] = React.useState<{ busy?: boolean; error?: string; done?: string } | null>(null);
  const components = view.groups.flatMap((g) => g.components);
  React.useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);
  const feed = typeof window === "undefined" ? `${base}/feed.xml` : new URL(`${base}/feed.xml`, window.location.href).toString();

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (way === "rss") return;
    if (!live) return setState({ error: "This is a preview: subscribing works on the published page." });
    setState({ busy: true });
    const res = await fetch(`${base}/subscribe`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ kind: way, target, componentIds: picked }),
    }).catch(() => null);
    const data = (await res?.json().catch(() => null)) as { state?: string; error?: string } | null;
    if (!res?.ok || !data?.state) return setState({ error: data?.error ?? "That did not work. Try again." });
    setState({ done: data.state === "check-email" ? w["sub.checkEmail"] : w["sub.done"] });
  };

  return (
    <div
      className="sp-dialog fixed inset-0 z-50 flex items-start justify-center overflow-y-auto bg-black/40 px-4 py-16 backdrop-blur-[2px]"
      onMouseDown={(e) => e.target === e.currentTarget && onClose()}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="sp-sub-title"
        className="relative w-full max-w-[420px] rounded-[var(--sp-radius)] border border-[var(--sp-line)] bg-[var(--sp-surface)] p-6 text-[var(--sp-fg)] shadow-2xl"
      >
        <button type="button" onClick={onClose} aria-label="Close" className="absolute top-4 right-4 rounded-md p-1 text-[var(--sp-muted)] hover:text-[var(--sp-fg)]">
          <X className="size-4" />
        </button>
        <h2 id="sp-sub-title" className="text-[18px] font-semibold tracking-tight">
          {w["sub.title"]}
        </h2>
        <p className="mt-1 text-[14px] text-[var(--sp-muted)]">{w["sub.intro"]}</p>
        {ways.length > 1 && (
          <div className="mt-4 flex flex-wrap gap-1 rounded-lg bg-[var(--sp-sunken)] p-1" role="tablist">
            {ways.map((k) => (
              <button
                key={k}
                type="button"
                role="tab"
                aria-selected={way === k}
                onClick={() => {
                  setWay(k);
                  setTarget("");
                  setState(null);
                }}
                className={cn(
                  "flex-1 rounded-md px-2.5 py-1.5 text-[13px] font-medium text-[var(--sp-muted)] transition-colors",
                  way === k && "bg-[var(--sp-surface)] text-[var(--sp-fg)] shadow-sm",
                )}
              >
                {w[`sub.${k}`]}
              </button>
            ))}
          </div>
        )}
        {state?.done ? (
          <p className="mt-5 flex items-start gap-2 text-[14px] text-[var(--sp-fg2)]">
            <CircleCheck className="mt-0.5 size-4 flex-none" style={{ color: "var(--sp-ok)" }} /> {state.done}
          </p>
        ) : way === "rss" ? (
          <div className="mt-5">
            <input
              readOnly
              value={feed}
              onFocus={(e) => e.currentTarget.select()}
              className="h-10 w-full rounded-lg border border-[var(--sp-line)] bg-transparent px-3 font-mono text-[12px] outline-none"
              aria-label="RSS feed address"
            />
            <a href={feed} className="mt-3 inline-flex text-[13px] font-medium text-[var(--sp-accent)] hover:underline">
              <Rss className="mr-1.5 size-3.5 self-center" /> {w["sub.rss"]}
            </a>
          </div>
        ) : (
          <form onSubmit={submit} className="mt-5 flex flex-col gap-3">
            <input
              type={way === "email" ? "email" : "url"}
              required
              value={target}
              onChange={(e) => setTarget(e.target.value)}
              placeholder={PLACEHOLDER[way]}
              aria-label={w[`sub.${way}`]}
              autoComplete={way === "email" ? "email" : "off"}
              className="h-10 w-full rounded-lg border border-[var(--sp-line)] bg-transparent px-3 text-[14px] outline-none focus:border-[var(--sp-accent)]"
            />
            {options.components && components.length > 1 && (
              <fieldset className="rounded-lg border border-[var(--sp-line)] px-3 py-2">
                <legend className="px-1 text-[12px] text-[var(--sp-muted)]">{w["sub.components"]}</legend>
                <div className="flex max-h-40 flex-col gap-1.5 overflow-y-auto py-1">
                  {components.map((c) => (
                    <label key={c.id} className="flex items-center gap-2 text-[13px]">
                      <input type="checkbox" checked={picked.includes(c.id)} onChange={(e) => setPicked((p) => (e.target.checked ? [...p, c.id] : p.filter((x) => x !== c.id)))} />
                      {c.name}
                    </label>
                  ))}
                </div>
              </fieldset>
            )}
            {state?.error && (
              <p className="text-[13px]" style={{ color: "var(--sp-bad)" }}>
                {state.error}
              </p>
            )}
            <button
              type="submit"
              disabled={state?.busy}
              className="h-10 rounded-lg text-[14px] font-semibold disabled:opacity-60"
              style={{ background: "var(--sp-accent)", color: "var(--sp-accent-fg)" }}
            >
              {w["sub.submit"]}
            </button>
          </form>
        )}
      </div>
    </div>
  );
}
