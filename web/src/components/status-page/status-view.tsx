import * as React from "react";
import { Bell, Rss } from "lucide-react";
import { cn } from "@/lib/utils";
import { cleanCss, fill, labelsOf, type StatusDesign, type StatusLevel } from "@/lib/status-page";
import type { NoticeView, StatusView as View } from "@/lib/api-types";
import { type SubscribeOptions, SubscribeDialog } from "./subscribe-dialog";
import { safeLocale, Words, FONTS, themeCss, useWords, LEVEL_COLOR, LevelIcon, LocalTime, duration, dayName } from "./status-parts";
import { Components, localDay } from "./status-components";

type StatusViewProps = {
  view: View;
  design: StatusDesign;
  /** Path the page's own links start with: "" on its own domain, /status/<slug> on the dashboard's. */
  base: string;
  /** Refresh every minute (the public page; not the editor's preview). */
  live?: boolean;
  /** Loads the data again, each minute on the public page. */
  refresh?: () => void;
  /** Shown above everything, like "Draft: only members see this page". */
  note?: string | null;
  /** The footer credit: the product's name, and a link only for the default one. */
  poweredBy: { name: string; url: string | null };
  /** Ways to subscribe the page offers; null shows no Subscribe button. */
  subscribe?: SubscribeOptions | null;
};

export function StatusView({ view, design, base, live, refresh, note, poweredBy, subscribe }: StatusViewProps) {
  React.useEffect(() => {
    if (!live || !refresh) return;
    const t = setInterval(refresh, 60_000);
    return () => clearInterval(t);
  }, [live, refresh]);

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
