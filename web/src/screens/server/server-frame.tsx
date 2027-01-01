import type * as React from "react";
import { PageHeader } from "@/components/shell/page-header";
import { SectionNav } from "@/components/shell/section-nav";
import { HiddenIp } from "@/components/ui/hidden-ip";
import { Badge } from "@/components/ui/misc";
import { Tooltip } from "@/components/ui/tooltip";
import { MakeDefaultButton } from "./default-button";

export type ServerFrameData = {
  server: { id: string; name: string; isLocal: boolean; status: string };
  /** Its admins; others see how it does, read-only. */
  manage: boolean;
  /** Who it is shared with sees whose server it is. */
  own: boolean;
  /** How it is reached; null for this machine and for those who only see it. */
  address: string | null;
  isDefault: boolean;
  canMakeDefault: boolean;
  /** Marks in the menu. */
  warn: { mesh: boolean; proxy: boolean; disk: boolean; updates: boolean; alerts: boolean };
  /** What is wrong with it; none when it is ready. */
  issues: string[];
};

/** The header and menu around every page of a server. */
export function ServerFrame({ data, children }: { data: ServerFrameData; children: React.ReactNode }) {
  const { server: row, manage, isDefault, canMakeDefault, warn, issues } = data;
  const serverId = row.id;
  const ready = issues.length === 0;
  const base = `/servers/${serverId}`;
  return (
    <>
      <PageHeader
        breadcrumbs={[{ label: "Servers", href: "/servers" }]}
        title={
          <span className="flex min-w-0 items-center gap-2.5">
            <span className="truncate">{row.name}</span>
            {row.isLocal && <Badge tone="accent">This server</Badge>}
            {isDefault && (
              <Tooltip content="New services go to this server unless you pick another" delay={0}>
                <span className="inline-flex">
                  <Badge tone="ok">Default</Badge>
                </span>
              </Tooltip>
            )}
          </span>
        }
        description={
          !manage ? (
            data.own ? (
              "View only. Admins of this organization manage the server."
            ) : (
              "Shared with your organization. You deploy services here; its owner manages the server."
            )
          ) : data.address === null ? undefined : (
            <HiddenIp text={data.address} />
          )
        }
        actions={
          <span className="flex items-center gap-2">
            {canMakeDefault && <MakeDefaultButton serverId={serverId} />}
            <Tooltip content={ready ? "Docker, the proxy and the worker are running." : issues.join(" · ")}>
              <span className="inline-flex h-7 items-center gap-2 rounded-full bg-surface px-3 text-xs font-medium text-fg ring-1 ring-line">
                <span
                  className={
                    ready ? "size-1.5 rounded-full bg-ok" : row.status === "validating" ? "size-1.5 animate-led rounded-full bg-info" : "size-1.5 animate-led rounded-full bg-warn"
                  }
                />
                {ready ? "Ready" : row.status === "validating" ? "Validating" : "Attention required"}
              </span>
            </Tooltip>
          </span>
        }
      />
      <div className="mx-auto flex w-full max-w-[1200px] flex-col gap-6 px-4 pt-4 pb-16 sm:px-8 lg:flex-row lg:gap-10 lg:pt-6">
        <SectionNav
          title={row.name}
          root={base}
          back={{ href: "/servers", label: "All servers" }}
          groups={
            !manage
              ? [
                  {
                    title: "Server",
                    items: [
                      { href: base, label: "General", icon: "Settings2", exact: true },
                      { href: `${base}/services`, label: "Services", icon: "Layers3" },
                      { href: `${base}/metrics`, label: "Metrics", icon: "Activity" },
                    ],
                  },
                ]
              : [
                  {
                    title: "Server",
                    items: [
                      { href: base, label: "General", icon: "Settings2", exact: true },
                      { href: `${base}/services`, label: "Services", icon: "Layers3" },
                      { href: `${base}/domains`, label: "Domains", icon: "Globe" },
                      { href: `${base}/network`, label: "Private network", icon: "Waypoints", warn: warn.mesh },
                      { href: `${base}/sharing`, label: "Sharing", icon: "Users" },
                    ],
                  },
                  {
                    title: "Platform",
                    items: [
                      { href: `${base}/proxy`, label: "Proxy", icon: "Network", warn: warn.proxy },
                      { href: `${base}/resources`, label: "Resources", icon: "Boxes" },
                      { href: `${base}/builds`, label: "Builds & deploys", icon: "Hammer" },
                    ],
                  },
                  {
                    title: "Operations",
                    items: [
                      { href: `${base}/terminal`, label: "Terminal", icon: "SquareTerminal" },
                      { href: `${base}/files`, label: "Files", icon: "FolderOpen" },
                      { href: `${base}/cleanup`, label: "Docker cleanup", icon: "Brush", warn: warn.disk },
                      { href: `${base}/updates`, label: "OS updates", icon: "Download", warn: warn.updates },
                      { href: `${base}/security`, label: "Image scans", icon: "ShieldCheck" },
                      { href: `${base}/metrics`, label: "Metrics", icon: "Activity" },
                      { href: `${base}/alerts`, label: "Alerts", icon: "BellRing", warn: warn.alerts },
                    ],
                  },
                  // This machine runs Serve itself: it cannot be removed.
                  ...(row.isLocal ? [] : [{ title: "Settings", items: [{ href: `${base}/danger`, label: "Danger zone", icon: "TriangleAlert" as const, danger: true }] }]),
                ]
          }
        />
        {/* Sections size their columns by this area, not the window: the menu beside it takes room. */}
        <div className="@container/page flex min-w-0 flex-1 flex-col gap-6">{children}</div>
      </div>
    </>
  );
}
