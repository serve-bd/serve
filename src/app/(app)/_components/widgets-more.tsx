import Link from "next/link";
import { ArrowUpRight } from "lucide-react";
import { Avatar, TimeAgo } from "@/components/ui/misc";
import { Led, StatusDot, statusText } from "@/components/ui/status";
import { formatUptime, UptimeBars } from "@/components/uptime-bars";
import type { Widget } from "@/lib/dashboard";
import { duration } from "@/lib/duration";
import { cannotMessage } from "@/lib/permissions";
import { cn, formatBytes, formatDuration } from "@/lib/utils";
import type { WidgetData } from "@/server/dashboard-widgets";
import { uptimePercent } from "@/server/monitoring/state";
import { ROW_PAD } from "./racks";
import { Frame, Hint, ViewAll } from "./widget-frame";
import { ServerUsage, TrafficChart } from "./widgets-client";

type ServiceRow = { serviceId: string; serviceName: string; projectId: string; projectName: string };
const serviceHref = (r: ServiceRow, tab = "") => `/projects/${r.projectId}/services/${r.serviceId}${tab}`;

/** One line of a list: a light, a name with a quiet note under it, and a value on the right. */
function Row({
  href,
  lead,
  title,
  note,
  value,
  bad,
  external,
}: {
  href?: string | null;
  lead?: React.ReactNode;
  title: React.ReactNode;
  note?: React.ReactNode;
  value?: React.ReactNode;
  bad?: boolean;
  external?: boolean;
}) {
  const body = (
    <>
      {lead}
      <span className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="truncate text-sm font-medium text-fg">{title}</span>
        {note && <span className="truncate text-xs text-muted-foreground">{note}</span>}
      </span>
      {value && <span className={cn("flex-none text-right text-xs tabular-nums", bad ? "text-bad" : "text-muted-foreground")}>{value}</span>}
    </>
  );
  const cls = cn("flex items-center gap-3 py-3", href && "transition-colors hover:bg-hover/60", ROW_PAD);
  if (!href) return <div className={cls}>{body}</div>;
  return external ? (
    <a href={href} target="_blank" rel="noopener noreferrer" className={cls}>
      {body}
    </a>
  ) : (
    <Link href={href} className={cls}>
      {body}
    </Link>
  );
}

/** A widget that lists rows: the first `limit`, how many more there are, or a line when there are none. */
function List<T>({ widget, rows, limit, empty, all, children }: { widget: Widget; rows: T[]; limit: number; empty: string; all?: string; children: (row: T) => React.ReactNode }) {
  const more = rows.length - Math.min(rows.length, limit);
  if (!rows.length)
    return (
      <Frame widget={widget}>
        <Hint>{empty}</Hint>
      </Frame>
    );
  return (
    <Frame widget={widget} flush action={all ? <ViewAll href={all} more={more} /> : more > 0 && <span className="flex-none text-xs text-muted-foreground">{more} more</span>}>
      {rows.slice(0, limit).map(children)}
    </Frame>
  );
}

function Tiles({ tiles }: { tiles: [label: string, value: React.ReactNode, note?: string, bad?: boolean][] }) {
  return (
    <dl className="grid grid-cols-[repeat(auto-fit,minmax(4.5rem,1fr))] gap-x-4 gap-y-5">
      {tiles.map(([label, value, note, bad]) => (
        <div key={label} className="flex min-w-0 flex-col gap-1">
          <dt className="text-xs font-medium text-faint">{label}</dt>
          <dd className={cn("font-display text-[26px] leading-none font-medium tabular-nums", bad ? "text-bad" : "text-fg")}>{value}</dd>
          {note && <dd className="truncate text-xs text-muted-foreground">{note}</dd>}
        </div>
      ))}
    </dl>
  );
}

const BACKUP_LED = { failed: "var(--bad)", none: "var(--idle)", running: "var(--info)", ok: "var(--ok)" } as const;
const MONITOR = { up: "Up", down: "Down", pending: "Checking", paused: "Paused" } as const;
const compact = (n: number) => new Intl.NumberFormat("en-US", { notation: "compact", maximumFractionDigits: 1 }).format(n);
const DAY = 86_400_000;

/** The widgets that read their own data (see server/dashboard-widgets.ts). */
export function renderMore(widget: Widget, data: WidgetData, limit: number): React.ReactNode {
  switch (widget.type) {
    case "progress": {
      const rows = data.progress ?? [];
      if (!rows.length) return null;
      return (
        <List widget={widget} rows={rows} limit={limit} empty="">
          {(d) => (
            <Row
              key={d.id}
              href={serviceHref(d, `/deployments/${d.id}`)}
              lead={<StatusDot status={d.status} kind="deployment" />}
              title={d.serviceName}
              note={d.projectName}
              value={
                <>
                  {statusText(d.status, "deployment")} · <TimeAgo date={d.createdAt} />
                </>
              }
            />
          )}
        </List>
      );
    }
    case "builds": {
      const rows = data.builds ?? [];
      const slowest = rows[0]?.ms || 1;
      return (
        <List widget={widget} rows={rows} limit={limit} empty="No finished deploys in the last 30 days.">
          {(b) => (
            <BarRow
              key={b.serviceId}
              href={serviceHref(b, "/deployments")}
              title={b.serviceName}
              share={b.ms / slowest}
              value={formatDuration(Math.round(b.ms))}
              hint={`Average of ${b.n} ${b.n === 1 ? "deploy" : "deploys"} in 30 days`}
            />
          )}
        </List>
      );
    }
    case "updates":
      return (
        <List widget={widget} rows={data.updates ?? []} limit={limit} empty="Every checked image is up to date.">
          {(u) => <Row key={u.serviceId} href={serviceHref(u)} title={u.serviceName} note={u.projectName} value={u.build ? "Newer build" : `Version ${u.version}`} />}
        </List>
      );
    case "uptime":
      return (
        <List widget={widget} rows={data.uptime ?? []} limit={limit} all="/monitoring" empty="No uptime checks yet. Turn one on in a service's Settings → Monitoring.">
          {(m) => {
            const status = m.enabled ? m.status : "paused";
            return (
              <Link key={m.serviceId} href={serviceHref(m)} className={cn("flex flex-col gap-2 py-3 transition-colors hover:bg-hover/60", ROW_PAD)}>
                <span className="flex items-baseline gap-3">
                  <span className="min-w-0 flex-1 truncate text-sm font-medium text-fg">{m.serviceName}</span>
                  <span className={cn("flex-none text-xs", status === "down" ? "text-bad" : "text-muted-foreground")}>{MONITOR[status]}</span>
                  <span className="w-14 flex-none text-right font-mono text-xs text-fg-2 tabular-nums">{formatUptime(uptimePercent(m.bars))}</span>
                </span>
                <UptimeBars bars={m.bars} height={18} />
              </Link>
            );
          }}
        </List>
      );
    case "incidents":
      return (
        <List widget={widget} rows={data.incidents ?? []} limit={limit} all="/monitoring" empty="No incidents.">
          {(i) => (
            <Row
              key={i.id}
              href={i.serviceId && i.projectId ? `/projects/${i.projectId}/services/${i.serviceId}` : i.serverId ? `/servers/${i.serverId}` : null}
              lead={<Led color={i.resolvedAt ? "var(--idle)" : i.severity === "warning" ? "var(--warn)" : "var(--bad)"} off={!!i.resolvedAt} />}
              title={i.title}
              note={i.resolvedAt ? <TimeAgo date={i.startedAt} /> : (i.detail ?? undefined)}
              value={i.resolvedAt ? `Lasted ${duration(i.startedAt, i.resolvedAt)}` : `Open for ${duration(i.startedAt, new Date().toISOString())}`}
              bad={!i.resolvedAt}
            />
          )}
        </List>
      );
    case "backups":
      if (data.backups === null) return null;
      return (
        <List widget={widget} rows={data.backups ?? []} limit={limit} empty="No databases yet.">
          {(b) => (
            <Row
              key={`${b.serviceId}:${b.target ?? ""}`}
              href={serviceHref(b, "/backups")}
              lead={<Led color={BACKUP_LED[b.state]} pulse={b.state === "running"} off={b.state === "none"} />}
              title={b.serviceName}
              note={
                b.next ? (
                  <>
                    Next <TimeAgo date={b.next} />
                  </>
                ) : (
                  "No schedule"
                )
              }
              value={
                b.state === "none" ? (
                  "No backup"
                ) : b.state === "running" ? (
                  "Running"
                ) : (
                  <>
                    {b.state === "failed" && "Failed "}
                    <TimeAgo date={b.at} />
                  </>
                )
              }
              bad={b.state === "failed"}
            />
          )}
        </List>
      );
    case "tasks":
      return (
        <List widget={widget} rows={data.tasks ?? []} limit={limit} empty="No scheduled tasks. Add one in a service's Tasks tab.">
          {(t) => (
            <Row
              key={t.id}
              href={serviceHref(t, "/tasks")}
              lead={
                <Led
                  color={t.lastStatus === "failed" ? "var(--bad)" : t.lastStatus === "running" ? "var(--info)" : t.lastStatus ? "var(--ok)" : "var(--idle)"}
                  pulse={t.lastStatus === "running"}
                  off={!t.lastStatus}
                />
              }
              title={t.name}
              note={t.serviceName}
              value={
                t.lastStatus === "failed" ? (
                  <>
                    Failed <TimeAgo date={t.lastRunAt} />
                  </>
                ) : t.lastStatus === "running" ? (
                  "Running"
                ) : t.next ? (
                  <>
                    Next <TimeAgo date={t.next} />
                  </>
                ) : (
                  "Schedule not valid"
                )
              }
              bad={t.lastStatus === "failed"}
            />
          )}
        </List>
      );
    case "certificates":
      return (
        <List widget={widget} rows={data.certificates ?? []} limit={limit} all="/certificates" empty="No certificates yet.">
          {(c) => {
            const broken = c.status === "failed" || c.status === "expired";
            const soon = c.expiresAt !== null && c.expiresAt.getTime() - Date.now() < 14 * DAY;
            return (
              <Row
                key={c.id}
                href="/certificates"
                lead={<StatusDot status={c.status} kind="certificate" />}
                title={c.name}
                note={c.autoRenew ? "Renews by itself" : "Does not renew by itself"}
                value={
                  broken || !c.expiresAt ? (
                    statusText(c.status, "certificate")
                  ) : (
                    <>
                      Expires <TimeAgo date={c.expiresAt} />
                    </>
                  )
                }
                bad={broken || soon}
              />
            );
          }}
        </List>
      );
    case "security": {
      const scans = data.security ?? { on: false, rows: [] };
      return (
        <List
          widget={widget}
          rows={scans.rows}
          limit={limit}
          empty={scans.on ? "No critical or high holes found." : "Image scans are off. Turn them on in a server's Security page."}
        >
          {(s) => (
            <Row
              key={s.serviceId}
              href={serviceHref(s, "/security")}
              title={s.serviceName}
              note={s.projectName}
              value={[s.critical && `${s.critical} critical`, s.high && `${s.high} high`].filter(Boolean).join(", ")}
              bad={s.critical > 0}
            />
          )}
        </List>
      );
    }
    case "traffic": {
      const t = data.traffic[widget.id];
      // Without a domain there is nothing to count: the widgets under it move up.
      if (t && !t.hasDomains) return null;
      return (
        <Frame widget={widget} title={widget.title?.trim() || (t?.projectName ? `Traffic of ${t.projectName}` : undefined)}>
          {!t ? (
            <Hint>{cannotMessage("logs.view")}</Hint>
          ) : !t.requests ? (
            <Hint>No requests in the last {t.hours === 24 ? "24 hours" : `${t.hours / 24} days`}.</Hint>
          ) : (
            <div className="flex flex-col gap-5">
              <Tiles
                tiles={[
                  ["Requests", compact(t.requests), t.hours === 24 ? "in 24 hours" : `in ${t.hours / 24} days`],
                  ["Errors", compact(t.errors), t.requests ? `${((t.errors / t.requests) * 100).toFixed(1)}% of all` : "server errors", t.errors > 0],
                  ["Response", t.avgMs === null ? "–" : formatDuration(Math.round(t.avgMs)), "on average"],
                ]}
              />
              <TrafficChart points={t.points} />
            </div>
          )}
        </Frame>
      );
    }
    case "service": {
      const s = data.service[widget.id];
      return (
        <Frame widget={widget} title={widget.title?.trim() || s?.serviceName} action={s && <ViewAll href={serviceHref(s)} more={0} />}>
          {s ? (
            <ServerUsage series={s.series} bytes />
          ) : (
            <Hint>
              {widget.options.serviceId ? "This service is gone, or you cannot open it. Pick another one in the widget's settings." : "Pick a service in the widget's settings."}
            </Hint>
          )}
        </Frame>
      );
    }
    case "busiest": {
      const rows = data.busiest ?? [];
      const most = rows[0]?.memory || 1;
      return (
        <List widget={widget} rows={rows} limit={limit} empty="No usage measured in the last minutes.">
          {(s) => (
            <BarRow
              key={s.serviceId}
              href={serviceHref(s, "/metrics")}
              title={s.serviceName}
              share={s.memory / most}
              value={`${s.cpu.toFixed(1)}% · ${formatBytes(s.memory, 0)}`}
              hint="CPU and memory now"
            />
          )}
        </List>
      );
    }
    case "storage": {
      const rows = data.storage ?? [];
      const most = rows[0]?.bytes || 1;
      return (
        <List widget={widget} rows={rows} limit={limit} empty="No volumes measured yet.">
          {(v) => <BarRow key={v.key} href={serviceHref(v)} title={v.label} share={v.bytes / most} value={formatBytes(v.bytes)} />}
        </List>
      );
    }
    case "sites":
      return (
        <List widget={widget} rows={data.sites ?? []} limit={limit} empty="No service has a domain yet.">
          {(s) => <Row key={s.serviceId} href={s.url} external title={s.address} note={s.serviceName} value={<ArrowUpRight className="size-3.5 text-faint" />} />}
        </List>
      );
    case "ai": {
      const ai = data.ai;
      const tokens = (n: number) => `${compact(n)} tokens`;
      return (
        <Frame widget={widget}>
          {!ai ? (
            <Hint>{cannotMessage("agent.use")}</Hint>
          ) : (
            <Tiles
              tiles={[
                ["You", `$${ai.mine.cost.toFixed(2)}`, tokens(ai.mine.tokens)],
                ...(ai.all
                  ? ([["Everyone", `$${ai.all.cost.toFixed(2)}`, ai.limit === null ? tokens(ai.all.tokens) : `of $${ai.limit.toFixed(2)} this month`]] as [
                      string,
                      string,
                      string,
                    ][])
                  : []),
              ]}
            />
          )}
        </Frame>
      );
    }
    case "feed":
      return (
        <List widget={widget} rows={data.feed ?? []} limit={limit} all="/activity" empty="No activity yet.">
          {(a) => <Row key={a.id} lead={<Avatar name={a.userName ?? "System"} />} title={a.message} note={a.userName ?? "System"} value={<TimeAgo date={a.createdAt} />} />}
        </List>
      );
    default:
      return null;
  }
}

/** A line with a bar under it: its share of the largest one. */
function BarRow({ href, title, share, value, hint }: { href: string; title: string; share: number; value: string; hint?: string }) {
  return (
    <Link href={href} title={hint} className={cn("flex flex-col gap-2 py-3 transition-colors hover:bg-hover/60", ROW_PAD)}>
      <span className="flex items-baseline gap-3">
        <span className="min-w-0 flex-1 truncate text-sm font-medium text-fg">{title}</span>
        <span className="flex-none font-mono text-xs text-muted-foreground tabular-nums">{value}</span>
      </span>
      <span className="h-1 overflow-hidden rounded-full bg-sunken">
        <span className="block h-full rounded-full bg-fg/35" style={{ width: `${Math.max(1, Math.min(100, share * 100))}%` }} />
      </span>
    </Link>
  );
}
