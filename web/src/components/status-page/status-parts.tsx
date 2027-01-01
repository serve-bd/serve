import * as React from "react";
import { CircleAlert, CircleCheck, CircleDashed, CircleX, TriangleAlert, Wrench } from "lucide-react";
import { type Labels, labelsOf, type StatusDesign, type StatusLevel } from "@/lib/status-page";

/* Theme tokens of the page itself: it never takes the dashboard's colors. */
const LIGHT = `--sp-bg:#f6f7f9;--sp-surface:#ffffff;--sp-sunken:#eef0f3;--sp-fg:#14161a;--sp-fg2:#3b3f46;--sp-muted:#6b7079;--sp-line:rgb(20 22 26/.09);--sp-ok:#1a9a52;--sp-warn:#c47a00;--sp-orange:#e0601b;--sp-bad:#d9342b;--sp-maint:#2f6fdb;--sp-idle:#cfd3da;color-scheme:light;`;

const DARK = `--sp-bg:#0c0d10;--sp-surface:#15171b;--sp-sunken:#1c1f24;--sp-fg:#f2f3f5;--sp-fg2:#c9ccd2;--sp-muted:#8b9099;--sp-line:rgb(255 255 255/.08);--sp-ok:#2fbf6c;--sp-warn:#e2a03a;--sp-orange:#f07a3a;--sp-bad:#f0564c;--sp-maint:#5b8ff0;--sp-idle:#30343b;color-scheme:dark;`;

export function themeCss(accent: string | null) {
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

export const FONTS: Record<StatusDesign["font"], string> = {
  sans: "var(--font-body), ui-sans-serif, system-ui, sans-serif",
  serif: '"Iowan Old Style", "Charter", "Source Serif Pro", Georgia, ui-serif, serif',
  mono: "var(--font-code), ui-monospace, SFMono-Regular, Menlo, monospace",
};

export const LEVEL_COLOR: Record<StatusLevel, string> = {
  operational: "var(--sp-ok)",
  maintenance: "var(--sp-maint)",
  degraded: "var(--sp-warn)",
  partial: "var(--sp-orange)",
  major: "var(--sp-bad)",
  unknown: "var(--sp-idle)",
};

export function LevelIcon({ level, className }: { level: StatusLevel; className?: string }) {
  const Icon = { operational: CircleCheck, maintenance: Wrench, degraded: TriangleAlert, partial: CircleAlert, major: CircleX, unknown: CircleDashed }[level];
  return <Icon className={className} style={{ color: LEVEL_COLOR[level] }} aria-hidden />;
}

/** The page's words and language, for every part below. */
export const Words = React.createContext<{ w: Labels; locale: string | undefined }>({ w: labelsOf({ labels: {} }), locale: undefined });

export const useWords = () => React.useContext(Words);

/** A locale the browser knows, else none (the visitor's own). */
export function safeLocale(locale: string | null) {
  if (!locale) return undefined;
  try {
    return Intl.DateTimeFormat.supportedLocalesOf([locale]).length ? locale : undefined;
  } catch {
    return undefined;
  }
}

/** Times in the visitor's own zone. The server renders UTC; the browser swaps in local time. */
export function LocalTime({ iso, withDate = true }: { iso: string; withDate?: boolean }) {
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
export const dayName = (day: string, locale: string | undefined) =>
  new Date(`${day}T00:00:00Z`).toLocaleDateString(locale ?? "en-US", { weekday: "short", month: "short", day: "numeric", year: "numeric", timeZone: "UTC" });

export function duration(fromIso: string, toIso: string | null) {
  const ms = (toIso ? Date.parse(toIso) : Date.now()) - Date.parse(fromIso);
  const m = Math.max(1, Math.round(ms / 60_000));
  if (m < 60) return `${m} min`;
  const h = m / 60;
  return h < 48 ? `${h.toFixed(h < 10 ? 1 : 0)} h` : `${Math.round(h / 24)} days`;
}
