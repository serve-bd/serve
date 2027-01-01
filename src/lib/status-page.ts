/**
 * Public status pages: the look a page can take, the status levels it shows and the pure rules
 * that turn checks and notices into those levels. No database here, so the editor's preview and
 * the tests use the same rules as the public page.
 */

export type StatusLevel = "operational" | "maintenance" | "degraded" | "partial" | "major" | "unknown";

export const LEVEL_TEXT: Record<StatusLevel, string> = {
  operational: "Operational",
  maintenance: "Under maintenance",
  degraded: "Degraded performance",
  partial: "Partial outage",
  major: "Major outage",
  unknown: "No data yet",
};

/** The banner over the page. */
const OVERALL_TEXT: Record<StatusLevel, string> = {
  operational: "All systems operational",
  maintenance: "Maintenance in progress",
  degraded: "Some systems are slow",
  partial: "Some systems are down",
  major: "Major outage",
  unknown: "Waiting for the first checks",
};

export type IncidentImpact = "minor" | "major" | "critical";
export type IncidentState = "investigating" | "identified" | "monitoring" | "resolved";
export type NoticeKind = "incident" | "maintenance";

export const INCIDENT_STATES: IncidentState[] = ["investigating", "identified", "monitoring", "resolved"];
export const STATE_TEXT: Record<IncidentState | "scheduled" | "in-progress" | "completed", string> = {
  investigating: "Investigating",
  identified: "Identified",
  monitoring: "Monitoring",
  resolved: "Resolved",
  scheduled: "Scheduled",
  "in-progress": "In progress",
  completed: "Completed",
};
export const IMPACT_TEXT: Record<IncidentImpact, string> = { minor: "Slow or partly broken", major: "Partly down", critical: "Fully down" };

type MaintenancePhase = "scheduled" | "in-progress" | "completed";

/** Where a maintenance window is now: by its times, unless it was completed early. */
export function maintenancePhase(n: { startsAt: string | null; endsAt: string | null; resolvedAt: string | null }, now = Date.now()): MaintenancePhase {
  if (n.resolvedAt) return "completed";
  if (n.startsAt && Date.parse(n.startsAt) > now) return "scheduled";
  if (n.endsAt && Date.parse(n.endsAt) <= now) return "completed";
  return "in-progress";
}

/* -------------------------------------------------------------------------- */
/*                                    Look                                    */
/* -------------------------------------------------------------------------- */

export type StatusTheme = "auto" | "light" | "dark";
export type StatusFont = "sans" | "serif" | "mono";
export type StatusCorners = "round" | "square";
export type StatusDensity = "comfortable" | "compact";
export const BAR_DAYS = [30, 60, 90] as const;

type StatusImage = { hash: string; mime: string };

/** A saved incident message: filled into the form in one click. */
export type StatusTemplate = { id: string; name: string; title: string; impact: IncidentImpact; body: string };

/**
 * Every fixed text on the public page, with its default. A page can reword or translate any of them;
 * {days} and {name} are filled in.
 */
export const DEFAULT_LABELS = {
  "overall.operational": OVERALL_TEXT.operational,
  "overall.maintenance": OVERALL_TEXT.maintenance,
  "overall.degraded": OVERALL_TEXT.degraded,
  "overall.partial": OVERALL_TEXT.partial,
  "overall.major": OVERALL_TEXT.major,
  "overall.unknown": OVERALL_TEXT.unknown,
  "level.operational": LEVEL_TEXT.operational,
  "level.maintenance": LEVEL_TEXT.maintenance,
  "level.degraded": LEVEL_TEXT.degraded,
  "level.partial": LEVEL_TEXT.partial,
  "level.major": LEVEL_TEXT.major,
  "level.unknown": LEVEL_TEXT.unknown,
  "state.investigating": STATE_TEXT.investigating,
  "state.identified": STATE_TEXT.identified,
  "state.monitoring": STATE_TEXT.monitoring,
  "state.resolved": STATE_TEXT.resolved,
  "state.scheduled": STATE_TEXT.scheduled,
  "state.in-progress": STATE_TEXT["in-progress"],
  "state.completed": STATE_TEXT.completed,
  updated: "Updated",
  planned: "Planned maintenance",
  past: "Past incidents",
  noIncidents: "No incidents in the last {days} days.",
  daysAgo: "{days} days ago",
  today: "Today",
  uptime: "uptime",
  responseTime: "Response time",
  started: "Started",
  lasted: "lasted",
  noData: "No data",
  postmortem: "Postmortem",
  outageOne: "{name} is unavailable",
  outageOnePast: "{name} was unavailable",
  poweredBy: "Powered by",
  subscribe: "RSS",
  "sub.button": "Subscribe",
  "sub.title": "Get updates",
  "sub.intro": "Hear about incidents and maintenance as they happen.",
  "sub.email": "Email",
  "sub.slack": "Slack",
  "sub.discord": "Discord",
  "sub.webhook": "Webhook",
  "sub.rss": "RSS",
  "sub.components": "Only these components",
  "sub.submit": "Subscribe",
  "sub.checkEmail": "Check your inbox: we sent a link to confirm.",
  "sub.done": "You are subscribed.",
  "msg.status": "Status",
  "msg.impact": "Impact",
  "msg.affected": "Affected",
  "msg.starts": "Starts",
  "msg.ends": "Ends",
  "msg.view": "View status page",
} as const;

export type LabelKey = keyof typeof DEFAULT_LABELS;
export type Labels = Record<LabelKey, string>;

export function labelsOf(design: Pick<StatusDesign, "labels">): Labels {
  const out = { ...DEFAULT_LABELS } as Labels;
  for (const [k, v] of Object.entries(design.labels ?? {})) if (k in out && typeof v === "string" && v.trim()) out[k as LabelKey] = v.trim();
  return out;
}

/** A label with its {placeholders} filled in. */
export function fill(text: string, values: Record<string, string | number>) {
  return text.replace(/\{(\w+)\}/g, (m, k: string) => (k in values ? String(values[k]) : m));
}

export type StatusDesign = {
  theme: StatusTheme;
  /** Hex color of links, buttons and the operational banner; null keeps the default green. */
  accent: string | null;
  /** Text under the page name. */
  description: string | null;
  logo: StatusImage | null;
  logoDark: StatusImage | null;
  /** Where the logo links to, like the company's website. */
  website: string | null;
  /** Show the page name next to the logo. */
  showName: boolean;
  days: (typeof BAR_DAYS)[number];
  showBars: boolean;
  showUptime: boolean;
  /** Average response time over the last day, per component. */
  showLatency: boolean;
  /** Days of past incidents to list; 0 hides the history. */
  historyDays: number;
  /** Outages found by uptime checks show up as incidents on their own. */
  autoIncidents: boolean;
  announcement: { text: string; tone: "info" | "warn" } | null;
  links: { label: string; url: string }[];
  footer: string | null;
  hideBadge: boolean;
  font: StatusFont;
  corners: StatusCorners;
  density: StatusDensity;
  /** Extra CSS for the page only. */
  css: string | null;
  /** Ask search engines not to list the page. */
  noindex: boolean;
  /** Reworded or translated texts (DEFAULT_LABELS); missing keys keep the default. */
  labels: Partial<Record<LabelKey, string>>;
  /** Language of dates and of the page, like "de" or "fr-CA"; null follows the visitor's browser. */
  locale: string | null;
};

export type StatusVisibility = "public" | "password" | "draft";

/* -------------------------------------------------------------------------- */
/*                                Subscriptions                               */
/* -------------------------------------------------------------------------- */

const SUBSCRIBER_KINDS = ["email", "slack", "discord", "webhook"] as const;
export type SubscriberKind = (typeof SUBSCRIBER_KINDS)[number];

/** Which ways to subscribe a page offers, and what subscribers hear about. */
export type SubscribeConfig = {
  email: boolean;
  slack: boolean;
  discord: boolean;
  webhook: boolean;
  rss: boolean;
  /** Subscribers may pick the components they care about. */
  components: boolean;
  /** Outages found by uptime checks are sent too (the page must show them). */
  outages: boolean;
};

/** A slug from a name: "Acme Cloud" → "acme-cloud". */
export function slugify(name: string) {
  return name
    .toLowerCase()
    .normalize("NFKD")
    .replace(/[̀-ͯ]/g, "")
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 48);
}

/** Custom CSS goes inside a <style> element: it must not be able to close it. */
export function cleanCss(css: string | null | undefined) {
  const out = (css ?? "").replace(/<\/?\s*style/gi, "").trim();
  return out || null;
}

export function formatPercent(value: number | null) {
  if (value === null) return "—";
  if (value >= 99.995) return "100%";
  return `${value.toFixed(value >= 99 ? 2 : 1)}%`;
}
