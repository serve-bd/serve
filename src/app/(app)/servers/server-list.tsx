"use client";

import { Tooltip } from "@/components/ui/tooltip";
import Link from "next/link";
import { ArrowRight, Plus, Server } from "lucide-react";
import { Badge, Card, EmptyState } from "@/components/ui/misc";
import { StatusLabel } from "@/components/ui/status";
import type { ServerInfo, ServerStatus } from "@/server/db/schema";
import { cn, formatBytes } from "@/lib/utils";
import { serverReachable, serverServicesText } from "@/lib/server-services";

type Row = {
  id: string;
  name: string;
  description: string | null;
  host: string;
  /** No public IP: reached through its tunnel. */
  tunnel: boolean;
  /** Its Tailscale address while Serve reaches it through a tailnet. */
  tailnetAddress?: string | null;
  port: number;
  username: string;
  isLocal: boolean;
  /** In the private network. */
  mesh: boolean;
  /** Organization that owns it, shown to Root admins; null for instance servers. */
  owner?: string | null;
  status: ServerStatus;
  statusMessage: string | null;
  info: ServerInfo;
  publicIp: string | null;
  lastSeenAt: string | null;
  services: number;
  running: number;
  /** Open resource alerts (disk, memory, CPU). */
  alerts: number;
};

/** A server shared with the organization: it deploys there, a Root admin manages it. */
type SharedRow = {
  id: string;
  name: string;
  description: string | null;
  status: ServerStatus;
  services: number;
  running: number /** Owned by the organization, seen by a member who does not manage it. */;
  own?: boolean;
};

export function ServerList({
  servers,
  shared = [],
  canAdd = true,
  defaultServerId = null,
}: {
  servers: Row[];
  shared?: SharedRow[];
  canAdd?: boolean;
  /** Where new services go unless someone picks another server. */
  defaultServerId?: string | null;
}) {
  if (!servers.length && !shared.length && !canAdd) {
    return (
      <Card>
        <EmptyState icon={<Server />} title="No servers yet" description={canAdd ? "Add a Linux server with SSH access to deploy to it." : "Ask an admin to add a server."} />
      </Card>
    );
  }
  return (
    <div className="grid grid-cols-1 gap-4 md:grid-cols-2 xl:grid-cols-3">
      {servers.map((s) => (
        <ServerCard key={s.id} server={s} isDefault={s.id === defaultServerId} />
      ))}
      {shared.map((s) => (
        <SharedCard key={s.id} server={s} isDefault={s.id === defaultServerId} />
      ))}
      {canAdd && <AddCard />}
    </div>
  );
}

function SharedCard({ server: s, isDefault }: { server: SharedRow; isDefault: boolean }) {
  return (
    <Link
      href={`/servers/${s.id}`}
      className="group flex flex-col overflow-hidden rounded-xl border border-line bg-surface transition-[border-color,box-shadow] hover:border-line-strong hover:shadow-md"
    >
      <div className="flex items-start gap-3 p-4">
        <span className="flex size-10 flex-none items-center justify-center rounded-xl bg-surface-2 text-fg-2 ring-1 ring-line">
          <Server className="size-5" />
        </span>
        <div className="flex min-w-0 flex-1 flex-col gap-0.5">
          {/* Badges wrap below a long name instead of squeezing it. */}
          <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
            <span className="max-w-full truncate text-base font-medium text-fg">{s.name}</span>
            {s.own ? <Badge>View only</Badge> : <Badge tone="info">Shared</Badge>}
            {isDefault && <DefaultBadge />}
          </div>
          <span className="truncate text-xs text-muted-foreground">{s.description || (s.own ? "This organization's server" : "Shared with this organization")}</span>
        </div>
        <ArrowRight className="size-4 flex-none text-faint transition-transform group-hover:translate-x-0.5 group-hover:text-fg-2" />
      </div>
      <div className="flex flex-1 flex-col gap-1.5 px-4 pb-4">
        <p className="text-xs leading-relaxed text-muted-foreground">
          {s.own ? "Admins of this organization manage it." : "You deploy services here. Its owner manages the server."}
        </p>
      </div>
      <div className="border-t border-line px-4 py-2.5 text-xs text-muted-foreground">
        {s.services === 0
          ? "None of your services"
          : serverReachable(s)
            ? `${s.running} of ${s.services} of your services running`
            : `${s.services} of your services · status unknown`}
      </div>
    </Link>
  );
}

function AddCard() {
  return (
    <Link
      href="/servers/new"
      className="group flex min-h-[188px] flex-col items-center justify-center gap-2 rounded-xl border border-dashed border-line-strong text-muted-foreground transition-colors hover:border-primary/50 hover:bg-primary-soft/40 hover:text-fg"
    >
      <span className="flex size-10 items-center justify-center rounded-xl bg-surface-2 ring-1 ring-line transition-colors group-hover:bg-primary group-hover:text-primary-foreground group-hover:ring-primary">
        <Plus className="size-5" />
      </span>
      <span className="text-sm font-medium">Add server</span>
    </Link>
  );
}

function ServerCard({ server: s, isDefault }: { server: Row; isDefault: boolean }) {
  const facts = [
    s.info.os,
    s.info.cpus ? `${s.info.cpus} CPU` : null,
    s.info.memory ? formatBytes(s.info.memory, 0) : null,
    s.info.docker ? `Docker ${s.info.docker}` : null,
  ].filter(Boolean);
  const problem = s.status === "unreachable" || s.status === "error";
  return (
    <Link
      href={`/servers/${s.id}`}
      className={cn(
        "group flex flex-col overflow-hidden rounded-xl border bg-surface transition-[border-color,box-shadow] hover:shadow-md",
        problem ? "border-bad/30 hover:border-bad/50" : "border-line hover:border-line-strong",
      )}
    >
      <div className="flex items-start gap-3 p-4">
        <span className={cn("flex size-10 flex-none items-center justify-center rounded-xl", s.isLocal ? "bg-fg text-bg" : "bg-surface-2 text-fg-2 ring-1 ring-line")}>
          <Server className="size-5" />
        </span>
        <div className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="truncate text-base font-medium text-fg">{s.name}</span>
          {/* Own row under the name, so a long name keeps its whole line. */}
          {(s.isLocal || isDefault || s.mesh || s.owner) && (
            <div className="mt-1 flex flex-wrap gap-1">
              {s.isLocal && <Badge tone="accent">This server</Badge>}
              {isDefault && <DefaultBadge />}
              {s.mesh && <Badge>Private network</Badge>}
              {s.owner && <Badge tone="info">{s.owner}</Badge>}
            </div>
          )}
        </div>
        <ArrowRight className="size-4 flex-none text-faint transition-transform group-hover:translate-x-0.5 group-hover:text-fg-2" />
      </div>
      <div className="flex flex-1 flex-col gap-1.5 px-4 pb-4">
        {s.statusMessage && s.status !== "ready" ? (
          <p className={cn("line-clamp-2 text-xs leading-relaxed", problem ? "text-bad" : "text-muted-foreground")}>{s.statusMessage}</p>
        ) : (
          <p className="truncate text-xs text-muted-foreground">
            {facts.length ? facts.join(" · ") : s.description || (s.isLocal ? "Runs this dashboard" : "Validate to read system details")}
          </p>
        )}
      </div>
      <div className="flex items-center justify-between gap-2 border-t border-line px-4 py-2.5 text-xs text-muted-foreground">
        <span className="flex min-w-0 items-center gap-2">
          <StatusLabel status={s.status} kind="server" className="flex-none text-xs" />
          <span className="text-faint">·</span>
          <span className="truncate">{serverServicesText(s)}</span>
        </span>
        {s.alerts > 0 && (
          <span className="inline-flex flex-none items-center gap-1.5 font-medium text-warn">
            <span className="size-1.5 rounded-full bg-warn" />
            {s.alerts} alert{s.alerts === 1 ? "" : "s"}
          </span>
        )}
      </div>
    </Link>
  );
}

/** New services go to this server unless someone picks another. */
function DefaultBadge() {
  return (
    <Tooltip content="New services go to this server unless you pick another" delay={0}>
      <span className="inline-flex">
        <Badge tone="ok">Default</Badge>
      </span>
    </Tooltip>
  );
}
