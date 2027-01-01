import { type ActionResult, callAction } from "@/lib/call-action";
import type { DnsStatus } from "@/lib/api-types";
import type { StatusCorners, StatusDensity, StatusFont, StatusTheme } from "@/lib/status-page";

export const createStatusPage = (input: { name: string; slug?: string }) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("status-pages/createStatusPage", [input]);

export const deleteStatusPage = (pageId: string) =>
  callAction<
    ActionResult<{
      warning: string;
    } | null>
  >("status-pages/deleteStatusPage", [pageId]);

/** Save the name, address and look. Logos are uploaded on their own. */
export const saveStatusPage = (
  pageId: string,
  input: {
    name: string;
    slug: string;
    design: {
      /** Text under the page name. */
      description: string | null;
      theme: StatusTheme;
      /** Hex color of links, buttons and the operational banner; null keeps the default green. */
      accent: string | null;
      /** Where the logo links to, like the company's website. */
      website: string | null;
      /** Show the page name next to the logo. */
      showName: boolean;
      days: 30 | 60 | 90;
      showBars: boolean;
      showUptime: boolean;
      /** Average response time over the last day, per component. */
      showLatency: boolean;
      /** Days of past incidents to list; 0 hides the history. */
      historyDays: number;
      /** Outages found by uptime checks show up as incidents on their own. */
      autoIncidents: boolean;
      announcement: {
        text: string;
        tone: "info" | "warn";
      } | null;
      links: {
        label: string;
        url: string;
      }[];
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
      labels: {
        uptime?: string;
        subscribe?: string;
        postmortem?: string;
        updated?: string;
        started?: string;
        lasted?: string;
        "overall.operational"?: string;
        "overall.maintenance"?: string;
        "overall.degraded"?: string;
        "overall.partial"?: string;
        "overall.major"?: string;
        "overall.unknown"?: string;
        "level.operational"?: string;
        "level.maintenance"?: string;
        "level.degraded"?: string;
        "level.partial"?: string;
        "level.major"?: string;
        "level.unknown"?: string;
        "state.investigating"?: string;
        "state.identified"?: string;
        "state.monitoring"?: string;
        "state.resolved"?: string;
        "state.scheduled"?: string;
        "state.in-progress"?: string;
        "state.completed"?: string;
        planned?: string;
        past?: string;
        noIncidents?: string;
        daysAgo?: string;
        today?: string;
        responseTime?: string;
        noData?: string;
        outageOne?: string;
        outageOnePast?: string;
        poweredBy?: string;
        "sub.button"?: string;
        "sub.title"?: string;
        "sub.intro"?: string;
        "sub.email"?: string;
        "sub.slack"?: string;
        "sub.discord"?: string;
        "sub.webhook"?: string;
        "sub.rss"?: string;
        "sub.components"?: string;
        "sub.submit"?: string;
        "sub.checkEmail"?: string;
        "sub.done"?: string;
        "msg.status"?: string;
        "msg.impact"?: string;
        "msg.affected"?: string;
        "msg.starts"?: string;
        "msg.ends"?: string;
        "msg.view"?: string;
      };
      /** Language of dates and of the page, like "de" or "fr-CA"; null follows the visitor's browser. */
      locale: string | null;
    };
  },
) => callAction<ActionResult>("status-pages/saveStatusPage", [pageId, input]);

export const uploadStatusLogo = (pageId: string, kind: "logo" | "logoDark" | "favicon", form: FormData) =>
  callAction<
    ActionResult<{
      hash: string;
    }>
  >("status-pages/uploadStatusLogo", [pageId, kind, form]);

export const removeStatusLogo = (pageId: string, kind: "logo" | "logoDark" | "favicon") => callAction<ActionResult>("status-pages/removeStatusLogo", [pageId, kind]);

export const setStatusVisibility = (
  pageId: string,
  input: {
    visibility: "password" | "public" | "draft";
    password?: string;
  },
) => callAction<ActionResult>("status-pages/setStatusVisibility", [pageId, input]);

/**
 * Give the page its own domain (or take it away). The dashboard's proxy serves it; with HTTPS on an
 * nginx proxy Serve asks Let's Encrypt for a certificate (Caddy and Traefik get their own).
 */
export const setStatusDomain = (
  pageId: string,
  input: {
    domain: string;
    https: boolean;
    tunnelId?: string | null;
    certificateId?: string | null;
  },
) =>
  callAction<
    ActionResult<{
      warning: string;
    } | null>
  >("status-pages/setStatusDomain", [pageId, input]);

/**
 * Where the page's domain points now, and where it should. Behind Cloudflare's proxy the answer is
 * Cloudflare's addresses: a connected Cloudflare account tells the real target, else it is "proxied".
 */
export const checkStatusDomain = (pageId: string) =>
  callAction<
    ActionResult<{
      status: DnsStatus;
      records: string[];
      expected: string | null;
      canCreate: boolean;
      needsProxy: boolean;
    }>
  >("status-pages/checkStatusDomain", [pageId]);

/** Create or set right the A record of the page's domain in Cloudflare (see pointStatusDomain). */
export const createStatusRecord = (pageId: string) => callAction<ActionResult>("status-pages/createStatusRecord", [pageId]);

export const addStatusComponent = (
  pageId: string,
  input: {
    serviceId: string | null;
    name: string;
    description: string | null;
    group: string | null;
  },
) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("status-pages/addStatusComponent", [pageId, input]);

export const updateStatusComponent = (
  componentId: string,
  input: {
    serviceId: string | null;
    name: string;
    description: string | null;
    group: string | null;
  },
) => callAction<ActionResult>("status-pages/updateStatusComponent", [componentId, input]);

export const removeStatusComponent = (componentId: string) => callAction<ActionResult>("status-pages/removeStatusComponent", [componentId]);

/** New order of a page's components: every id of the page, top first. */
export const reorderStatusComponents = (pageId: string, ids: string[]) => callAction<ActionResult>("status-pages/reorderStatusComponents", [pageId, ids]);

/** Post an incident (with its first message) or plan a maintenance window. */
export const createStatusNotice = (
  pageId: string,
  input: {
    kind: "maintenance" | "incident";
    title: string;
    impact: "critical" | "minor" | "major";
    state: string;
    componentIds: string[];
    body: string;
    startsAt: string | null;
    endsAt: string | null;
    /** Tell subscribers (default). Team channels hear every post. */
    notify?: boolean;
    /** Only these subscriber types; left out: every type the page offers. */
    kinds?: ("email" | "webhook" | "slack" | "discord")[] | null;
    /** Only these team channels; left out: the page's own. */
    channels?: string[] | null;
  },
) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("status-pages/createStatusNotice", [pageId, input]);

/** A new message on an incident; "resolved" closes it. Maintenance messages keep its times. */
export const addStatusUpdate = (
  noticeId: string,
  input: {
    state: string;
    body: string;
    notify?: boolean;
    kinds?: ("email" | "webhook" | "slack" | "discord")[] | null;
    channels?: string[] | null;
  },
) => callAction<ActionResult>("status-pages/addStatusUpdate", [noticeId, input]);

/** Change an incident's title, impact, components or times (typos, a wider outage than first thought). */
export const editStatusNotice = (
  noticeId: string,
  input: {
    title: string;
    impact: string;
    componentIds: string[];
    startsAt: string | null;
    endsAt: string | null;
    postmortem?: string | null;
  },
) => callAction<ActionResult>("status-pages/editStatusNotice", [noticeId, input]);

export const deleteStatusNotice = (noticeId: string) => callAction<ActionResult>("status-pages/deleteStatusNotice", [noticeId]);

/** Save an incident message to reuse; a template with the same name is replaced. */
export const saveStatusTemplate = (
  pageId: string,
  input: {
    name: string;
    title: string;
    impact: "critical" | "minor" | "major";
    body: string;
  },
) => callAction<ActionResult>("status-pages/saveStatusTemplate", [pageId, input]);

export const deleteStatusTemplate = (pageId: string, templateId: string) => callAction<ActionResult>("status-pages/deleteStatusTemplate", [pageId, templateId]);

/** Which ways to subscribe the page offers, and the team channels that get every post. */
export const saveStatusSubscriptions = (
  pageId: string,
  input: {
    subscribe: {
      email: boolean;
      slack: boolean;
      discord: boolean;
      webhook: boolean;
      rss: boolean;
      components: boolean;
      outages: boolean;
    };
    teamChannelIds: string[];
  },
) => callAction<ActionResult>("status-pages/saveStatusSubscriptions", [pageId, input]);

export const removeStatusSubscriber = (subscriberId: string) => callAction<ActionResult>("status-pages/removeStatusSubscriber", [subscriberId]);

/** More subscribers for the list, or a search (email addresses; webhooks by type only). */
export const listStatusSubscribers = (
  pageId: string,
  input: {
    q?: string;
    kind?: string;
    offset?: number;
  },
) =>
  callAction<
    ActionResult<{
      offset: number;
      hasMore: boolean;
      rows: {
        id: string;
        kind: "email" | "webhook" | "slack" | "discord";
        target: string;
        componentIds: string[];
        confirmed: boolean;
        failures: number;
        lastError: string | null;
        lastSentAt: string | null;
        createdAt: string;
      }[];
    }>
  >("status-pages/listStatusSubscribers", [pageId, input]);
