import { CronExpressionParser } from "cron-parser";
import { and, asc, desc, eq, gte, inArray, isNotNull, isNull, sql } from "drizzle-orm";
import { allWidgets, type DashboardLayout, TRAFFIC_HOURS, type Widget, widgetLimit, type WidgetType } from "@/lib/dashboard";
import { pickPrimaryDomain } from "@/lib/domains";
import type { ProjectSummary } from "@/app/(app)/_components/project-card";
import { monthStart } from "@/server/agent/usage";
import { requestSeries } from "@/server/analytics";
import type { OrgContext } from "@/server/auth";
import { db, schema } from "@/server/db";
import { latestServiceSamples, metricSeries } from "@/server/metrics";
import { incidentRows, orgMonitors } from "@/server/monitoring/queries";
import { recentActivity } from "@/server/queries";
import { cardVolumes } from "@/server/services/card-volumes";
import { getSettings } from "@/server/settings";
import { certificatesWithServers } from "@/server/ssl/certificates";

/*
 * Data of the overview widgets that need more than projects, servers and deployments. Each one is
 * read only when the member's layout has the widget. Everything is limited to `projects`: the
 * organization's projects the member can open.
 */

type Named = { serviceId: string; serviceName: string; projectId: string; projectName: string };

/** The next time a cron expression fires, or null when it cannot be read. */
export function nextRun(cron: string, tz: string, now = new Date()): Date | null {
  try {
    return CronExpressionParser.parse(cron, { tz, currentDate: now }).next().toDate();
  } catch {
    return null;
  }
}

/** Every service of the projects, with its project: rows of other tables are named and limited by it. */
function namesOf(projects: ProjectSummary[]) {
  return new Map<string, Named>(projects.flatMap((p) => p.services.map((s) => [s.id, { serviceId: s.id, serviceName: s.name, projectId: p.id, projectName: p.name }])));
}

/** Rows with a service id, named; rows of services the member cannot open are dropped. */
function named<T extends { serviceId: string }>(rows: T[], names: Map<string, Named>): (T & Named)[] {
  return rows.flatMap((r) => {
    const n = names.get(r.serviceId);
    return n ? [{ ...r, ...n }] : [];
  });
}

async function progress(ids: string[]) {
  return db
    .select({ id: schema.deployment.id, serviceId: schema.deployment.serviceId, status: schema.deployment.status, createdAt: schema.deployment.createdAt })
    .from(schema.deployment)
    .where(and(inArray(schema.deployment.serviceId, ids), inArray(schema.deployment.status, ["waiting", "queued", "building", "deploying"])))
    .orderBy(asc(schema.deployment.createdAt))
    .limit(50);
}

/** How long successful deploys take per service, over 30 days, slowest first. */
async function builds(ids: string[]) {
  const ms = sql<number>`avg(extract(epoch from ${schema.deployment.finishedAt} - ${schema.deployment.startedAt}) * 1000)`.mapWith(Number);
  return db
    .select({ serviceId: schema.deployment.serviceId, ms, n: sql<number>`count(*)::int` })
    .from(schema.deployment)
    .where(
      and(
        inArray(schema.deployment.serviceId, ids),
        eq(schema.deployment.status, "success"),
        isNotNull(schema.deployment.startedAt),
        isNotNull(schema.deployment.finishedAt),
        gte(schema.deployment.createdAt, new Date(Date.now() - 30 * 86_400_000)),
      ),
    )
    .groupBy(schema.deployment.serviceId)
    .orderBy(desc(ms));
}

/** Open incidents first, then the latest closed ones. */
async function incidents(ctx: OrgContext) {
  const [open, recent] = await Promise.all([
    incidentRows({ organizationId: ctx.org.id, openOnly: true, limit: 200 }),
    // More than are shown: those of projects the member cannot open drop out.
    incidentRows({ organizationId: ctx.org.id, limit: 200 }),
  ]);
  return [...open, ...recent.filter((i) => i.resolvedAt)].filter((i) => !i.projectId || ctx.canAccessProject(i.projectId));
}

export type BackupState = "failed" | "none" | "running" | "ok";
const BACKUP_ORDER: BackupState[] = ["failed", "none", "running", "ok"];

/** Every database and stack backup with how its last run went: trouble first. */
async function backups(ids: string[]) {
  const [services, last, settings] = await Promise.all([
    db
      .select({ id: schema.service.id, type: schema.service.type, database: schema.service.database, composeBackups: schema.service.composeBackups })
      .from(schema.service)
      .where(and(inArray(schema.service.id, ids), isNull(schema.service.parentServiceId))),
    db
      .selectDistinctOn([schema.backup.serviceId, schema.backup.target], {
        serviceId: schema.backup.serviceId,
        target: schema.backup.target,
        status: schema.backup.status,
        createdAt: schema.backup.createdAt,
      })
      .from(schema.backup)
      .where(inArray(schema.backup.serviceId, ids))
      .orderBy(schema.backup.serviceId, schema.backup.target, desc(schema.backup.createdAt)),
    getSettings(),
  ]);
  return services
    .flatMap((s) => [
      ...(s.type === "database" ? [{ serviceId: s.id, target: null as string | null, cron: s.database?.backupSchedule ?? null }] : []),
      ...Object.entries(s.composeBackups ?? {}).map(([target, cfg]) => ({ serviceId: s.id, target: target as string | null, cron: cfg.schedule })),
    ])
    .map(({ cron, ...b }) => {
      const run = last.find((l) => l.serviceId === b.serviceId && l.target === b.target);
      const state: BackupState = !run ? "none" : run.status === "failed" ? "failed" : run.status === "running" ? "running" : "ok";
      return { ...b, state, at: run?.createdAt ?? null, next: cron ? nextRun(cron, settings.timezone) : null };
    })
    .sort((a, b) => BACKUP_ORDER.indexOf(a.state) - BACKUP_ORDER.indexOf(b.state) || (a.at?.getTime() ?? 0) - (b.at?.getTime() ?? 0));
}

async function certificates(orgId: string) {
  const rows = await certificatesWithServers(orgId);
  const failed = (s: string) => s === "failed" || s === "expired";
  return rows
    .map(({ certificate: c }) => ({ id: c.id, name: c.name, status: c.status, expiresAt: c.expiresAt, autoRenew: c.autoRenew }))
    .sort((a, b) => Number(failed(b.status)) - Number(failed(a.status)) || (a.expiresAt?.getTime() ?? Infinity) - (b.expiresAt?.getTime() ?? Infinity));
}

/** Known holes in the images services run. `on`: whether any server scans at all. */
async function security(ids: string[]) {
  const [[on], scans] = await Promise.all([
    db
      .select({ id: schema.server.id })
      .from(schema.server)
      .innerJoin(schema.service, eq(schema.service.serverId, schema.server.id))
      .where(and(eq(schema.server.imageScan, true), inArray(schema.service.id, ids)))
      .limit(1),
    db.select({ serviceId: schema.imageScan.serviceId, counts: schema.imageScan.counts }).from(schema.imageScan).where(inArray(schema.imageScan.serviceId, ids)),
  ]);
  const rows = [...Map.groupBy(scans, (s) => s.serviceId)].map(([serviceId, list]) => {
    const sum = (key: "critical" | "high") => list.reduce((n, s) => n + (s.counts?.[key] ?? 0), 0);
    return { serviceId, critical: sum("critical"), high: sum("high") };
  });
  return { on: !!on, rows: rows.filter((r) => r.critical || r.high).sort((a, b) => b.critical - a.critical || b.high - a.high) };
}

/** Services whose registry has a newer build of the same tag, or a higher version. */
async function updates(ids: string[]) {
  const rows = await db
    .select({ serviceId: schema.service.id, check: schema.service.imageCheck })
    .from(schema.service)
    .where(and(inArray(schema.service.id, ids), isNotNull(schema.service.imageCheck)));
  return rows.flatMap((r) => {
    const build = r.check?.images.some((i) => i.newerBuild) ?? false;
    const version = r.check?.images.find((i) => i.newerVersion)?.newerVersion ?? null;
    return build || version ? [{ serviceId: r.serviceId, build, version }] : [];
  });
}

async function busiest(ids: string[]) {
  const wanted = new Set(ids);
  return (await latestServiceSamples()).filter((s) => wanted.has(s.serviceId)).sort((a, b) => b.memory - a.memory);
}

/** Measured volumes, largest first. A volume two services share shows once. */
async function storage(ids: string[]) {
  const services = await db
    .select({
      id: schema.service.id,
      type: schema.service.type,
      name: schema.service.name,
      slug: schema.service.slug,
      serverId: schema.service.serverId,
      runtime: schema.service.runtime,
      database: schema.service.database,
    })
    .from(schema.service)
    .where(inArray(schema.service.id, ids));
  if (!services.length) return [];
  const sizes = await db
    .select()
    .from(schema.volumeSize)
    .where(inArray(schema.volumeSize.serverId, [...new Set(services.map((s) => s.serverId))]));
  const seen = new Set<string>();
  return services
    .flatMap((s) => cardVolumes(s, sizes).flatMap((v) => (v.bytes === null ? [] : [{ serviceId: s.id, key: `${s.serverId}:${v.name}`, label: v.label, bytes: v.bytes }])))
    .filter((v) => !seen.has(v.key) && seen.add(v.key))
    .sort((a, b) => b.bytes - a.bytes);
}

/** The main address of each service that has one. */
async function sites(ids: string[]) {
  const rows = await db.select().from(schema.domain).where(inArray(schema.domain.serviceId, ids));
  return [...Map.groupBy(rows, (d) => d.serviceId)].flatMap(([serviceId, list]) => {
    const d = pickPrimaryDomain(list);
    // A wildcard name is not an address anyone can open.
    if (!d || d.hostname.includes("*")) return [];
    const path = d.pathPrefix === "/" ? "" : d.pathPrefix;
    return [{ serviceId, address: d.hostname + path, url: `${d.https || d.tunnelId ? "https" : "http"}://${d.hostname}${path}` }];
  });
}

/** Scheduled tasks that are on: a failed last run first, then the next to run. */
async function tasks(ids: string[]) {
  const [rows, settings] = await Promise.all([
    db
      .select({
        id: schema.scheduledTask.id,
        serviceId: schema.scheduledTask.serviceId,
        name: schema.scheduledTask.name,
        schedule: schema.scheduledTask.schedule,
        lastStatus: schema.scheduledTask.lastStatus,
        lastRunAt: schema.scheduledTask.lastRunAt,
      })
      .from(schema.scheduledTask)
      .where(and(inArray(schema.scheduledTask.serviceId, ids), eq(schema.scheduledTask.enabled, true))),
    getSettings(),
  ]);
  return rows
    .map(({ schedule, ...t }) => ({ ...t, next: nextRun(schedule, settings.timezone) }))
    .sort((a, b) => Number(b.lastStatus === "failed") - Number(a.lastStatus === "failed") || (a.next?.getTime() ?? Infinity) - (b.next?.getTime() ?? Infinity));
}

/** This month's AI use: the member's own, and everyone's for who manages the providers. */
async function ai(ctx: OrgContext) {
  const u = schema.aiUsage;
  const read = async (own: boolean) => {
    const [row] = await db
      .select({
        tokens: sql<number>`coalesce(sum(${u.inputTokens}::bigint + ${u.cachedTokens} + ${u.cacheWriteTokens} + ${u.outputTokens}), 0)`.mapWith(Number),
        cost: sql<number>`coalesce(sum(${u.cost}), 0)`.mapWith(Number),
      })
      .from(u)
      .where(and(eq(u.organizationId, ctx.org.id), gte(u.createdAt, monthStart()), own ? eq(u.userId, ctx.user.id) : undefined));
    return row;
  };
  const everyone = ctx.can("integrations.manage");
  const [mine, all, [settings]] = await Promise.all([
    read(true),
    everyone ? read(false) : null,
    everyone ? db.select({ limit: schema.aiSettings.monthlyLimit }).from(schema.aiSettings).where(eq(schema.aiSettings.organizationId, ctx.org.id)) : [],
  ]);
  return { mine, all, limit: settings?.limit ?? null };
}

/** Requests through the proxy to the domains of one project, or of all. */
async function traffic(widget: Widget, projects: ProjectSummary[]) {
  const hours = widget.options.hours ?? TRAFFIC_HOURS[0];
  const picked = widget.options.projectId ? projects.filter((p) => p.id === widget.options.projectId) : projects;
  const ids = picked.flatMap((p) => p.services.map((s) => s.id));
  const domains = ids.length ? await db.select({ hostname: schema.domain.hostname }).from(schema.domain).where(inArray(schema.domain.serviceId, ids)) : [];
  const series = await requestSeries([...new Set(domains.map((d) => d.hostname))], hours, 48);
  const requests = series.reduce((n, p) => n + p.requests, 0);
  return {
    hours,
    hasDomains: domains.length > 0,
    projectName: widget.options.projectId ? (picked[0]?.name ?? null) : null,
    points: series.map((p) => ({ t: p.t, v: p.requests })),
    requests,
    errors: series.reduce((n, p) => n + p.s5xx, 0),
    avgMs: requests ? series.reduce((n, p) => n + p.avgMs * p.requests, 0) / requests : null,
  };
}

export async function widgetData(ctx: OrgContext, layout: DashboardLayout, projects: ProjectSummary[]) {
  const widgets = allWidgets(layout);
  const names = namesOf(projects);
  const ids = [...names.keys()];
  /** Runs `load` when the layout has the widget; undefined otherwise. */
  const when = async <T>(type: WidgetType, load: () => Promise<T>) => (widgets.some((w) => w.type === type) ? load() : undefined);
  /** The same for lists per service: named, and empty without services. */
  const list = <T extends { serviceId: string }>(type: WidgetType, load: (ids: string[]) => Promise<T[]>) =>
    when(type, async () => (ids.length ? named(await load(ids), names) : []));
  /** One result per widget, for widgets whose options pick what to read. */
  const each = async <T>(type: WidgetType, load: (w: Widget) => Promise<T>) =>
    Object.fromEntries(await Promise.all(widgets.filter((w) => w.type === type).map(async (w) => [w.id, await load(w)] as const))) as Record<string, T>;
  const feedLimit = Math.max(1, ...widgets.filter((w) => w.type === "feed").map(widgetLimit));

  const [progressRows, buildRows, incidentList, monitors, backupRows, certs, scans, updateRows, busy, volumes, siteRows, taskRows, feed, aiUse, trafficBy, seriesBy] =
    await Promise.all([
      list("progress", progress),
      list("builds", builds),
      when("incidents", () => incidents(ctx)),
      when("uptime", async () => (await orgMonitors(ctx.org.id)).filter((m) => ctx.canAccessProject(m.projectId))),
      // The same permission as a service's Backups page.
      ctx.can("databases.backups") ? list("backups", backups) : null,
      when("certificates", () => certificates(ctx.org.id)),
      when("security", async () => {
        if (!ids.length) return { on: false, rows: [] };
        const s = await security(ids);
        return { on: s.on, rows: named(s.rows, names) };
      }),
      list("updates", updates),
      list("busiest", busiest),
      list("storage", storage),
      list("sites", sites),
      list("tasks", tasks),
      when("feed", () => recentActivity(ctx.org.id, feedLimit, ctx.projectIds)),
      when("ai", async () => (ctx.can("agent.use") ? ai(ctx) : null)),
      // Request numbers need the same permission as on a service's own page.
      each("traffic", async (w) => (ctx.can("logs.view") ? traffic(w, projects) : null)),
      each("service", async (w) => {
        const service = w.options.serviceId ? names.get(w.options.serviceId) : undefined;
        return service ? { ...service, series: await metricSeries(service.serviceId, 6, 48).catch(() => []) } : null;
      }),
    ]);
  return {
    progress: progressRows,
    builds: buildRows,
    incidents: incidentList,
    uptime: monitors,
    backups: backupRows,
    certificates: certs,
    security: scans,
    updates: updateRows,
    busiest: busy,
    storage: volumes,
    sites: siteRows,
    tasks: taskRows,
    feed,
    ai: aiUse,
    traffic: trafficBy,
    service: seriesBy,
  };
}

export type WidgetData = Awaited<ReturnType<typeof widgetData>>;
