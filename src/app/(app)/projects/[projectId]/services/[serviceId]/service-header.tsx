"use client";

import { hasDataTools } from "@/server/services/types";
import { tagColorClass } from "@/lib/tags";
import * as React from "react";
import Link from "next/link";
import { usePathname, useSearchParams } from "next/navigation";
import { useRouter } from "@/hooks/use-router";
import useSWR from "swr";
import {
  Activity,
  ArchiveRestore,
  ArrowLeft,
  ArrowUpRight,
  Boxes,
  Braces,
  CalendarClock,
  Construction,
  Copy,
  FolderInput,
  FolderOpen,
  GitBranch,
  GitPullRequest,
  Globe,
  LayoutDashboard,
  Play,
  Plug,
  Power,
  Rocket,
  RotateCw,
  ScrollText,
  Settings,
  ShieldCheck,
  Square,
  SquareTerminal,
  Table2,
  Users,
} from "lucide-react";
import { ServicePicker, type ServiceNavItem, useServiceSidebar } from "./service-nav";
import { AlertTriangle } from "lucide-react";
import { AskAgent } from "@/components/agent/ask-agent";
import { TopBar } from "@/components/shell/page-header";
import { ServiceSwitcher, type SiblingService } from "./service-switcher";
import { MoveServicesDialog } from "@/components/move-services-dialog";
import { CloneServiceDialog } from "@/components/clone-service-dialog";
import { pickPrimaryDomain } from "@/lib/domains";
import { Button, buttonVariants } from "@/components/ui/button";
import { StatusLabel } from "@/components/ui/status";
import { Menu, MenuContent, MenuItem, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import { ServiceIcon } from "@/components/service-icon";
import { useConfirm } from "@/components/ui/confirm";
import { useAction } from "@/hooks/use-action";
import { deployService, serviceControl } from "@/server/actions/services";
import { setMaintenance } from "@/server/actions/maintenance";
import { TimeAgo } from "@/components/ui/misc";
import type { ServiceLive } from "@/server/service-data";
import type { ServiceIssue } from "@/server/services/issues";
import { cn } from "@/lib/utils";
import { useCan, useCannot } from "@/components/permissions";

type Props = {
  project: { id: string; name: string };
  /** Services of the same environment, for the breadcrumb switcher. */
  siblings: SiblingService[];
  environment: string;
  service: {
    id: string;
    name: string;
    type: string;
    icon: string | null;
    /** The serve-compose.yml stack that made it. */
    stack?: string | null;
    engine: string | null;
    sourceType: "git" | "image" | "dockerfile" | "upload" | null;
    sourceLabel: string;
    environmentId: string;
    isPreview: boolean;
    /** Open previews, for an app that can have them (the Previews tab); null for other services. */
    previews: number | null;
    /** Image scans are on for its server. */
    security: boolean;
    /** The app a preview belongs to. */
    parent: { id: string; name: string; pr: number } | null;
    /** Its server records metrics (CPU, memory). Off: the Metrics tab shows request counts only (with a domain), or is hidden. */
    metrics: boolean;
    tags?: { name: string; color: string }[];
  };
  initialLive: ServiceLive;
  server: { id: string; name: string } | null;
  ports: { label: string; url: string | null; protocol: "tcp" | "udp" }[];
  /** Maintenance mode, for services with domains. */
  maintenance: { enabled: boolean; since: string | null } | null;
  /** Problems that need attention (see serviceIssues), worst first. */
  issues: ServiceIssue[];
  /** Pages of a page, by its path segment (settings sections, backup pages): they open under it in the menu. */
  subNav: Record<string, { id: string; label: string; group?: string }[]>;
  children: React.ReactNode;
};

export function useServiceLive(serviceId: string, fallback?: ServiceLive) {
  return useSWR<ServiceLive>(`/api/services/${serviceId}/live`, {
    fallbackData: fallback,
    // Status changes arrive as live events; this only catches containers changing on their own.
    refreshInterval: 15_000,
  });
}

export function ServiceHeader({ project, environment, service, initialLive, server, ports, maintenance, issues, siblings, subNav, children }: Props) {
  const pathname = usePathname();
  const search = useSearchParams();
  const router = useRouter();
  const confirm = useConfirm();
  const { data, mutate } = useServiceLive(service.id, initialLive);
  const live = data ?? initialLive;
  // Settings saved since the running deployment, while no deploy is on its way to apply them.
  const pending = live.pendingChanges === true && !["building", "deploying", "queued"].includes(live.status);
  const base = `/projects/${project.id}/services/${service.id}`;

  const deploy = useAction(() => deployService(service.id), {
    onSuccess: (d) => {
      void mutate();
      router.push(`${base}/deployments/${d.id}`);
    },
  });
  const control = useAction((cmd: "stop" | "start" | "restart") => serviceControl(service.id, cmd), {
    onSuccess: () => void mutate(),
  });
  const toggleMaintenance = useAction((enabled: boolean) => setMaintenance(service.id, { enabled }));
  const turnOnMaintenance = async () => {
    if (
      await confirm({
        title: `Put ${service.name} in maintenance?`,
        description: "Every domain of this service answers with the maintenance page (HTTP 503) until you turn it off. The app keeps running.",
        confirmLabel: "Turn on maintenance",
      })
    )
      toggleMaintenance.run(true);
  };

  const can = useCan();
  const cannot = useCannot();
  const tabHref = (tab: ServiceIssue["tab"]) => (tab === "overview" ? base : `${base}/${tab}`);
  /** Worst issue tone for a tab (the Overview tab only marks incidents). */
  // What the page shows itself (the image updates strip) stays out of the banner.
  // On the Security page the list itself says it.
  const banner = issues.filter((i) => !i.onPage && !(i.tab === "security" && pathname.startsWith(tabHref("security"))));
  const tabIssue = (href: string) => {
    const hit = issues.filter((i) => tabHref(i.tab) === href);
    return hit.length ? (hit.some((i) => i.tone === "bad") ? "bad" : "warn") : null;
  };
  // `href` names the page (and its issues); `to` is where it links when that differs.
  type Page = Omit<ServiceNavItem, "active" | "issue">;
  const pages: Page[] = [
    { href: base, label: "Overview", icon: LayoutDashboard, group: "Monitor" },
    { href: `${base}/deployments`, label: "Deployments", icon: Rocket, group: "Monitor" },
    ...(service.previews !== null ? [{ href: `${base}/previews`, label: "Previews", icon: GitPullRequest, group: "Monitor" as const, count: service.previews }] : []),
    ...(can("logs.view") ? [{ href: `${base}/logs`, label: "Logs", icon: ScrollText, group: "Monitor" as const }] : []),
    // Request counts come from the proxy: only a service with a domain has them.
    ...(service.metrics || live.domains.length > 0 ? [{ href: `${base}/metrics`, label: "Metrics", icon: Activity, group: "Monitor" as const }] : []),
    ...(service.security ? [{ href: `${base}/security`, label: "Security", icon: ShieldCheck, group: "Monitor" as const }] : []),
    ...(can("console.access")
      ? [
          { href: `${base}/console`, label: "Console", icon: SquareTerminal, group: "Work with it" as const },
          { href: `${base}/files`, label: "Files", icon: FolderOpen, group: "Work with it" as const },
        ]
      : []),
    ...(service.type === "database" && hasDataTools(service.engine) && can("console.access")
      ? [{ href: `${base}/data`, label: "Data", icon: Table2, group: "Work with it" as const }]
      : []),
    { href: `${base}/variables`, label: "Variables", icon: Braces, group: "Configure" },
    ...(service.type !== "database" ? [{ href: `${base}/domains`, label: "Domains & ports", icon: Globe, group: "Configure" as const }] : []),
    ...(service.type !== "database" ? [{ href: `${base}/tasks`, label: "Tasks", icon: CalendarClock, group: "Configure" as const }] : []),
    ...(can("databases.backups") && ["database", "compose", "app"].includes(service.type)
      ? [{ href: `${base}/backups`, label: "Backups", icon: ArchiveRestore, group: "Configure" as const }]
      : []),
    ...(service.type === "database" && !service.isPreview && hasDataTools(service.engine)
      ? [{ href: `${base}/branches`, label: "Branches", icon: GitBranch, group: "Configure" as const }]
      : []),
    ...(service.type === "database" && !service.isPreview && ["postgres", "mysql", "mariadb", "mongodb", "clickhouse"].includes(service.engine ?? "")
      ? [{ href: `${base}/users`, label: "Users", icon: Users, group: "Configure" as const }]
      : []),
    ...(can("services.manage")
      ? [{ href: `${base}/settings`, to: `${base}/settings/${subNav.settings?.[0]?.id ?? "general"}`, label: "Settings", icon: Settings, group: "Configure" as const }]
      : []),
  ];
  // A page's own pages: "" is the page itself (Backups), others are segments below it.
  const subPages = (segment: string) => {
    const root = `${base}/${segment}`;
    // Domains & ports shows one section at a time on one page (?section=…; the first is the page itself).
    if (segment === "domains") {
      const list = subNav.domains ?? [];
      const current = pathname === root ? (search.get("section") ?? list[0]?.id) : null;
      return list.map((s, i) => ({ href: i === 0 ? root : `${root}?section=${s.id}`, label: s.label, active: s.id === current }));
    }
    const here = pathname.startsWith(`${root}/`) ? pathname.slice(root.length + 1).split("/")[0] : "";
    return (subNav[segment] ?? []).map((s) => ({ href: s.id ? `${root}/${s.id}` : root, label: s.label, group: s.group, active: s.id === here, danger: s.id === "danger" }));
  };
  const navItems: ServiceNavItem[] = pages.map((p) => ({
    ...p,
    active: p.href === base ? pathname === base : pathname.startsWith(p.href),
    issue: tabIssue(p.href),
    sub: subPages(p.href.slice(base.length + 1)),
  }));

  useServiceSidebar({
    items: navItems,
    base,
    name: service.parent ? `${service.parent.name} · PR #${service.parent.pr}` : service.name,
    projectHref: `/projects/${project.id}?env=${encodeURIComponent(environment)}`,
  });

  const primary = pickPrimaryDomain(live.domains);
  const stopped = live.status === "stopped";
  const [moving, setMoving] = React.useState(false);
  const [cloning, setCloning] = React.useState(false);
  // Never deployed: nothing runs yet, so there is nothing to restart or stop.
  const notDeployed = live.status === "idle";
  const busy = ["building", "deploying", "restarting"].includes(live.status);
  // Crashed: no container is up and Docker gave up restarting it, so there is nothing to stop.
  const crashed = live.status === "crashed";
  const preview = service.parent?.pr ?? null;
  const parentMe = service.parent ? (siblings.find((s) => s.id === service.parent!.id) ?? null) : null;
  const me: SiblingService = {
    id: service.id,
    name: service.name,
    type: service.type,
    icon: service.icon,
    engine: service.engine,
    sourceType: service.sourceType,
    status: live.status,
  };

  return (
    <>
      {/* Thin header: breadcrumbs only. Title, actions and tabs belong to the page. */}
      <TopBar
        heading={false}
        items={[
          { label: "Projects", href: "/projects" },
          { label: project.name, href: `/projects/${project.id}` },
          { label: environment, href: `/projects/${project.id}?env=${environment}` },
          {
            label: (
              <ServiceSwitcher
                projectId={project.id}
                current={parentMe ?? me}
                environment={environment}
                services={siblings.some((s) => s.id === (parentMe ?? me).id) ? siblings : [...siblings, parentMe ?? me]}
              />
            ),
          },
          // A preview is part of its app: shown as a step below it, not as a service of its own.
          ...(service.parent && preview ? [{ label: `PR #${preview}`, href: `/projects/${project.id}/services/${service.parent.id}/previews` }] : []),
        ]}
      />
      <div className="mx-auto flex w-full max-w-[1200px] flex-col gap-5 px-4 pt-7 sm:px-8">
        {service.parent && (
          <Link
            href={`/projects/${project.id}/services/${service.parent.id}`}
            className="-mb-1 inline-flex w-fit items-center gap-1.5 rounded-lg text-sm font-medium text-muted-foreground transition-colors hover:text-fg"
          >
            <ArrowLeft className="size-4" /> Back to {service.parent.name}
          </Link>
        )}
        <div className="flex flex-col gap-4 sm:flex-row sm:flex-wrap sm:items-center sm:justify-between">
          <div className="flex min-w-0 items-start gap-3.5 sm:flex-[1_1_20rem] sm:items-center">
            <ServiceIcon type={service.type} engine={service.engine} icon={service.icon} source={service.sourceType} size="lg" />
            <div className="flex min-w-0 flex-1 flex-col gap-1">
              <div className={cn("flex min-w-0 items-center gap-3", preview && "flex-wrap gap-y-1.5")}>
                <h1 className="truncate text-xl leading-tight font-medium">{service.parent?.name ?? service.name}</h1>
                {preview && <span className="shrink-0 rounded-full bg-info-soft px-2.5 py-0.5 text-xs font-medium text-info">Preview · PR #{preview}</span>}
                <StatusLabel status={live.status} className="shrink-0 rounded-full bg-surface-2 px-2.5 py-0.5 text-xs ring-1 ring-line" />
                {service.tags?.map((t) => (
                  <Link
                    key={t.name}
                    href="/tags"
                    className={cn("hidden h-5 shrink-0 items-center rounded-full px-2 text-xs font-medium ring-1 sm:inline-flex", tagColorClass(t.color))}
                  >
                    {t.name}
                  </Link>
                ))}
              </div>
              <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 text-sm text-muted-foreground">
                {service.stack && (
                  <span className="inline-flex items-center gap-1" title={`Part of the ${service.stack} stack (serve-compose.yml)`}>
                    <Boxes className="size-3 shrink-0 text-faint" />
                    {service.stack}
                  </span>
                )}
                {service.sourceLabel && <span className="max-w-full truncate font-mono text-xs">{service.sourceLabel}</span>}
                {primary && (
                  <a
                    href={`${primary.https ? "https" : "http"}://${primary.hostname}`}
                    target="_blank"
                    rel="noreferrer"
                    className="inline-flex min-w-0 max-w-full items-center gap-0.5 text-primary hover:underline"
                  >
                    <span className="truncate">{primary.hostname}</span>
                    <ArrowUpRight className="size-3 shrink-0" />
                  </a>
                )}
                {ports.map((p) =>
                  p.url ? (
                    <a
                      key={p.label}
                      href={p.url}
                      target="_blank"
                      rel="noreferrer"
                      title="Published port"
                      className="inline-flex min-w-0 max-w-full items-center gap-1 font-mono text-xs text-fg-2 hover:text-primary"
                    >
                      <Plug className="size-3 shrink-0 text-faint" />
                      <span className="truncate">{portOnly(p.label)}</span>
                    </a>
                  ) : (
                    <span key={p.label} title="Published UDP port" className="inline-flex min-w-0 items-center gap-1 font-mono text-xs text-fg-2">
                      <Plug className="size-3 shrink-0 text-faint" />
                      <span className="truncate">{portOnly(p.label)}/udp</span>
                    </span>
                  ),
                )}
              </div>
            </div>
          </div>
          {/* Roles that cannot deploy only look: no Manage or Deploy buttons. */}
          {can("services.deploy") && (
            <div className="grid grid-cols-2 gap-2 sm:ml-auto sm:flex sm:flex-none sm:items-center">
              {crashed && <AskAgent className="max-sm:col-span-2" question="This service crashed. Why, and how do I fix it?" />}
              <Menu>
                <MenuTrigger
                  disabled={!can("services.deploy")}
                  title={cannot("services.deploy")}
                  className={cn(buttonVariants({ variant: "secondary", size: "sm" }), "h-9 gap-1.5 sm:h-8 disabled:cursor-not-allowed")}
                >
                  <Power className="size-3.5" /> Manage
                </MenuTrigger>
                <MenuContent>
                  {notDeployed ? (
                    <MenuItem disabled>
                      <Rocket /> Deploy first to start it
                    </MenuItem>
                  ) : stopped ? (
                    <MenuItem onClick={() => control.run("start")}>
                      <Play /> Start
                    </MenuItem>
                  ) : (
                    <MenuItem onClick={() => control.run("restart")} disabled={busy}>
                      <RotateCw /> Restart
                    </MenuItem>
                  )}
                  {!service.isPreview && can("services.manage") && (
                    <>
                      <MenuSeparator />
                      <MenuItem onClick={() => setMoving(true)}>
                        <FolderInput /> Move to project…
                      </MenuItem>
                      <MenuItem onClick={() => setCloning(true)}>
                        <Copy /> Clone…
                      </MenuItem>
                    </>
                  )}
                  {maintenance && (
                    <>
                      <MenuSeparator />
                      <MenuItem onClick={() => (maintenance.enabled ? toggleMaintenance.run(false) : turnOnMaintenance())} disabled={toggleMaintenance.pending}>
                        <Construction /> {maintenance.enabled ? "Turn off maintenance mode" : "Maintenance mode…"}
                      </MenuItem>
                    </>
                  )}
                  {!stopped && !notDeployed && !crashed && (
                    <>
                      <MenuSeparator />
                      <MenuItem
                        danger
                        disabled={busy}
                        onClick={async () => {
                          if (
                            await confirm({
                              title: `Stop ${service.name}?`,
                              description: "Containers are stopped and traffic gets an unavailable page until you start it again.",
                              confirmLabel: "Stop service",
                              danger: true,
                            })
                          )
                            control.run("stop");
                        }}
                      >
                        <Square /> Stop
                      </MenuItem>
                    </>
                  )}
                </MenuContent>
              </Menu>
              <MoveServicesDialog serviceIds={[service.id]} environmentId={service.environmentId} open={moving} onOpenChange={setMoving} />
              {!service.isPreview && can("services.manage") && (
                <CloneServiceDialog
                  service={{ id: service.id, name: service.name, type: service.type, environmentId: service.environmentId, projectId: project.id, serverId: server?.id ?? null }}
                  open={cloning}
                  onOpenChange={setCloning}
                />
              )}
              <Button
                variant="primary"
                size="sm"
                className="relative h-9 sm:h-8"
                onClick={async () => {
                  // A first deploy starts nothing that runs; a redeploy replaces what does, so it asks first.
                  const first = live.status === "idle" || live.status === "stopped";
                  if (
                    !first &&
                    !(await confirm({
                      title: `Redeploy ${service.name}?`,
                      description:
                        service.type === "database"
                          ? "The database restarts with its current settings. Connections drop until it is back: a few seconds, or longer for a new major version. The data stays."
                          : `${service.sourceType === "git" ? "Builds the latest commit and starts it" : "Starts a new version"} with the current settings. It takes over once it is healthy; if it fails, the running version stays.${pending ? " Saved setting changes apply with it." : ""}`,
                      confirmLabel: "Redeploy",
                    }))
                  )
                    return;
                  deploy.run();
                }}
                loading={deploy.pending}
                disabled={!can("services.deploy")}
                title={cannot("services.deploy") ?? (pending ? "Settings changed since the last deploy. Redeploy to apply them." : undefined)}
                aria-description={pending ? "Settings changed since the last deploy" : undefined}
              >
                <Rocket /> {live.status === "idle" || live.status === "stopped" ? "Deploy" : "Redeploy"}
                {pending && (
                  <span className="absolute -top-1 -right-1 flex size-2.5">
                    <span className="absolute inline-flex size-full animate-ping rounded-full bg-warn opacity-60 motion-reduce:hidden" />
                    <span className="relative inline-flex size-2.5 rounded-full bg-warn ring-2 ring-bg" />
                  </span>
                )}
              </Button>
            </div>
          )}
        </div>
        {banner.length > 0 && (
          <div className={cn("flex items-start gap-3 rounded-xl border px-4 py-3 text-sm", issues[0].tone === "bad" ? "border-bad/30 bg-bad-soft" : "border-warn/30 bg-warn-soft")}>
            <AlertTriangle className={cn("mt-0.5 size-4 flex-none", issues[0].tone === "bad" ? "text-bad" : "text-warn")} />
            <div className="flex min-w-0 flex-1 flex-col gap-1">
              <p className="font-medium text-fg">{banner.length === 1 ? "This service needs attention" : `${banner.length} problems need attention`}</p>
              <ul className="flex flex-col gap-0.5">
                {banner.map((i) => (
                  <li key={`${i.tab}:${i.text}`} className="flex flex-wrap items-baseline gap-x-2 text-fg-2">
                    <span className="min-w-0">{i.text}</span>
                    {!(i.tab === "overview" ? pathname === base : pathname.startsWith(tabHref(i.tab))) && (
                      <Link href={tabHref(i.tab)} className="font-medium whitespace-nowrap text-primary hover:underline">
                        {i.tab === "domains" ? "Open Domains & ports" : i.tab === "deployments" ? "See deployments" : i.tab === "security" ? "Open Security" : "Open overview"}
                      </Link>
                    )}
                  </li>
                ))}
              </ul>
            </div>
          </div>
        )}
        {maintenance?.enabled && (
          <div className="flex flex-wrap items-center gap-x-4 gap-y-2 rounded-xl border border-warn/30 bg-warn-soft px-4 py-3 text-sm">
            <Construction className="size-4 flex-none text-warn" />
            <p className="min-w-0 flex-[1_1_16rem] text-fg-2">
              <span className="font-medium text-fg">Maintenance mode is on.</span> Visitors see the maintenance page on every domain
              {maintenance.since ? (
                <>
                  {" "}
                  since <TimeAgo date={maintenance.since} />
                </>
              ) : null}
              .
            </p>
            {(can("services.manage") || can("services.deploy")) && (
              <div className="flex flex-none items-center gap-2">
                {can("services.manage") && can("services.deploy") && (
                  <Link href={`${base}/settings/maintenance`} className="text-sm font-medium text-fg-2 hover:text-fg">
                    Edit page
                  </Link>
                )}
                {can("services.deploy") && (
                  <Button size="sm" onClick={() => toggleMaintenance.run(false)} loading={toggleMaintenance.pending}>
                    Turn off
                  </Button>
                )}
              </div>
            )}
          </div>
        )}
        <ServicePicker items={navItems} />
      </div>
      {/* Pages size their columns by this area, not the window: the sidebar beside it takes room. */}
      <div className="@container/page min-w-0">{children}</div>
    </>
  );
}

/** "2.29.58.146:15432" as ":15432": the server's address stays off a shared screen; the link keeps it. */
function portOnly(label: string) {
  const m = label.match(/(:\d+)$/);
  return m ? m[1] : label;
}
