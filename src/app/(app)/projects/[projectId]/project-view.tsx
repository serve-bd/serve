"use client";

import * as React from "react";
import Link from "next/link";
import { useRouter } from "@/hooks/use-router";
import useSWR from "swr";
import { AlertTriangle, ArrowUpRight, Check, ChevronDown, Copy, Layers3, Play, Plus, Settings, Square } from "lucide-react";
import { ServersChip } from "./servers-chip";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { Button, buttonVariants } from "@/components/ui/button";
import { Card, EmptyState, TimeAgo } from "@/components/ui/misc";
import { StatusLabel } from "@/components/ui/status";
import { Menu, MenuContent, MenuItem, MenuLabel, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import { Dialog, DialogBody, DialogClose, DialogContent, DialogFooter, DialogHeader } from "@/components/ui/dialog";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { ServiceIcon } from "@/components/service-icon";
import { projectColor } from "@/components/shell/project-color";
import { useAction } from "@/hooks/use-action";
import { controlEnvironment, createEnvironment } from "@/server/actions/projects";
import { controlGroups } from "@/lib/service-control";
import { useConfirm } from "@/components/ui/confirm";
import type { ServiceCardData } from "@/server/project-data";
import type { KeptData } from "@/server/services/kept-data";
import { CloneEnvironmentDialog } from "./clone-environment";
import { ProjectCanvas } from "./project-canvas";
import { KeptList, useKeptActions } from "./kept-data";
import { WaitingMark } from "./waiting-mark";
import { ViewToggle } from "@/components/view-toggle";
import { Tooltip } from "@/components/ui/tooltip";
import { cn } from "@/lib/utils";
import { useCan } from "@/components/permissions";

type Props = {
  project: { id: string; name: string; description: string | null; color: string; groupServices: boolean };
  environments: { id: string; name: string }[];
  environment: { id: string; name: string };
  initialServices: ServiceCardData[];
  /** Data deleted services left behind, shown on the canvas. */
  initialKept: KeptData[];
  view: "grid" | "list" | "canvas";
  /** Saved canvas positions of this environment. */
  positions: Record<string, { x: number; y: number }>;
};

/** Picks the environment, and holds what acts on all of it: new, clone, start all and stop all. */
function EnvironmentSwitcher({
  project,
  environments,
  environment,
  view,
  services,
  onDone,
}: Pick<Props, "project" | "environments" | "environment" | "view"> & { services: ServiceCardData[]; onDone: () => void }) {
  const suffix = view === "grid" ? "" : `&view=${view}`;
  const can = useCan();
  const router = useRouter();
  const confirm = useConfirm();
  const power = useAction((command: "stop" | "start") => controlEnvironment(environment.id, command), { onSuccess: onDone });
  const toStop = controlGroups(services, "stop").flat().length;
  const toStart = controlGroups(services, "start").flat().length;
  const plural = (n: number) => `${n} service${n === 1 ? "" : "s"}`;
  const [open, setOpen] = React.useState(false);
  const [cloning, setCloning] = React.useState(false);
  const { run, pending } = useAction((name: string) => createEnvironment(project.id, name), {
    onSuccess: () => setOpen(false),
  });
  return (
    <>
      <Menu>
        <MenuTrigger className={buttonVariants({ variant: "secondary", size: "sm" })}>
          <span className="size-1.5 rounded-full bg-ok" />
          {environment.name}
          <ChevronDown className="!size-3.5 text-muted-foreground" />
        </MenuTrigger>
        <MenuContent align="start">
          <MenuLabel>Environments</MenuLabel>
          {environments.map((e) => (
            <MenuItem key={e.id} onClick={() => router.push(`/projects/${project.id}?env=${e.name}${suffix}`)}>
              <span className="flex-1">{e.name}</span>
              {e.id === environment.id && <Check className="!text-primary" />}
            </MenuItem>
          ))}
          {can("projects.manage") && (
            <>
              <MenuSeparator />
              <MenuItem onClick={() => setOpen(true)}>
                <Plus /> New environment
              </MenuItem>
              <MenuItem onClick={() => setCloning(true)}>
                <Copy /> Clone {environment.name}…
              </MenuItem>
            </>
          )}
          {can("services.deploy") && services.length > 0 && (
            <>
              <MenuSeparator />
              <MenuItem disabled={!toStart} onClick={() => void power.run("start")}>
                <Play /> <span className="flex-1">Start all</span>
                {toStart > 0 && <span className="text-xs text-faint tabular-nums">{toStart}</span>}
              </MenuItem>
              <MenuItem
                danger
                disabled={!toStop}
                onClick={async () => {
                  const ok = await confirm({
                    title: `Stop ${plural(toStop)} in ${environment.name}?`,
                    description: "Their sites and APIs go offline until you start them again. Data stays. Apps stop first, then databases.",
                    confirmLabel: "Stop all",
                    danger: true,
                  });
                  if (ok) await power.run("stop");
                }}
              >
                <Square /> <span className="flex-1">Stop all</span>
                {toStop > 0 && <span className="text-xs tabular-nums opacity-70">{toStop}</span>}
              </MenuItem>
            </>
          )}
        </MenuContent>
      </Menu>
      <CloneEnvironmentDialog projectId={project.id} environment={environment} open={cloning} onOpenChange={setCloning} />
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent size="sm">
          <form
            onSubmit={async (e) => {
              e.preventDefault();
              const name = String(new FormData(e.currentTarget).get("name"));
              const res = await run(name);
              if (res) router.push(`/projects/${project.id}?env=${name.trim().toLowerCase()}${suffix}`);
            }}
          >
            <DialogHeader title="New environment" description="Environments have their own services, variables and domains, like staging and production." />
            <DialogBody>
              <Field label="Name">
                <Input name="name" required autoFocus placeholder="staging" pattern="[a-z0-9][a-z0-9-]*" />
              </Field>
            </DialogBody>
            <DialogFooter>
              <DialogClose render={<Button variant="ghost" size="sm" />}>Cancel</DialogClose>
              <Button type="submit" variant="primary" size="sm" loading={pending}>
                Create environment
              </Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>
    </>
  );
}

const sourceKind = (s: ServiceCardData) => (s.source && s.type === "app" ? (s.source.includes("/") && !s.source.includes(":") ? "git" : "image") : null);

function openDomain(e: React.SyntheticEvent, s: ServiceCardData) {
  e.preventDefault();
  window.open(`${s.domainHttps ? "https" : "http"}://${s.domain}`, "_blank", "noopener");
}

/**
 * A link inside the card's own link: HTML allows no <a> in an <a>, so a span that Tab reaches and
 * Enter opens, like a link.
 */
function innerLink(open: (e: React.SyntheticEvent) => void) {
  return {
    role: "link",
    tabIndex: 0,
    onClick: open,
    onKeyDown: (e: React.KeyboardEvent) => {
      if (e.key !== "Enter") return;
      e.stopPropagation();
      open(e);
    },
  } as const;
}

const innerFocus = "outline-none focus-visible:ring-2 focus-visible:ring-primary focus-visible:ring-offset-2 focus-visible:ring-offset-surface";

function ServiceCard({ projectId, s }: { projectId: string; s: ServiceCardData }) {
  const router = useRouter();
  return (
    <Link
      href={`/projects/${projectId}/services/${s.id}`}
      className={cn(
        "group flex h-full flex-col rounded-xl border bg-surface transition-[border-color,box-shadow,transform] duration-200 hover:-translate-y-0.5 hover:shadow-md",
        s.issues[0]?.tone === "bad"
          ? "border-bad/40 hover:border-bad/60"
          : s.issues[0]?.tone === "warn"
            ? "border-warn/40 hover:border-warn/60"
            : "border-line hover:border-line-strong",
      )}
    >
      <div className="flex items-start gap-3 p-4">
        <ServiceIcon type={s.type} engine={s.engine} icon={s.icon} source={sourceKind(s)} />
        <div className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="flex items-center gap-2">
            <span className="truncate text-sm font-medium text-fg">{s.name}</span>
            <ServersChip s={s} />
          </span>
          <span className="truncate text-xs text-muted-foreground">{s.source ?? (s.engine ? s.engine : s.type)}</span>
        </div>
      </div>
      <div className="flex flex-1 flex-col gap-2 px-4 pb-4">
        {s.domain ? (
          <span
            {...innerLink((e) => openDomain(e, s))}
            className={cn("inline-flex w-fit max-w-full items-center gap-1 truncate rounded text-sm text-primary hover:underline", innerFocus)}
          >
            <span className="truncate">{s.domain}</span>
            <ArrowUpRight className="size-3 shrink-0" />
          </span>
        ) : (
          <span className="text-sm text-faint">{s.type === "database" ? "Private network only" : "No domain"}</span>
        )}
      </div>
      {s.issues.length > 0 && (
        <span
          title={s.issues.map((i) => i.text).join("\n")}
          {...innerLink((e) => {
            e.preventDefault();
            router.push(`/projects/${projectId}/services/${s.id}${s.issues[0].tab === "overview" ? "" : `/${s.issues[0].tab}`}`);
          })}
          className={cn(
            "mx-4 mb-3 flex items-start gap-2 rounded-lg px-2.5 py-2 text-xs leading-snug",
            innerFocus,
            s.issues[0].tone === "bad" ? "bg-bad-soft text-bad" : "bg-warn-soft text-warn",
          )}
        >
          <AlertTriangle className="mt-px size-3.5 flex-none" />
          <span className="min-w-0 flex-1 text-fg-2">
            <span className="line-clamp-2">{s.issues[0].text}</span>
            {s.issues.length > 1 && <span className="text-muted-foreground"> · {s.issues.length - 1} more</span>}
          </span>
        </span>
      )}
      <div className="flex items-center justify-between gap-2 border-t border-line px-4 py-2.5">
        <StatusLabel status={s.status} className="text-xs" />
        {s.lastDeploy?.status === "waiting" ? (
          <WaitingMark />
        ) : (
          s.lastDeploy && (
            <span className="truncate text-xs text-faint">
              <TimeAgo date={s.lastDeploy.createdAt} />
            </span>
          )
        )}
      </div>
    </Link>
  );
}

/**
 * One service as a row of the list view. Its columns follow the list's own width (not the
 * window's), so the name always keeps room: the domain, then the server, show only with space.
 */
function ServiceRow({ projectId, s }: { projectId: string; s: ServiceCardData }) {
  const issue = s.issues[0];
  return (
    <Link href={`/projects/${projectId}/services/${s.id}`} className="group flex items-center gap-3 px-4 py-3 transition-colors hover:bg-fg/[0.025] sm:gap-4">
      <ServiceIcon type={s.type} engine={s.engine} icon={s.icon} source={sourceKind(s)} size="sm" />
      <span className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="flex items-center gap-1.5">
          <span className="truncate text-sm font-medium text-fg">{s.name}</span>
          <ServersChip s={s} />
          {issue && (
            <span title={s.issues.map((i) => i.text).join("\n")} className={cn("flex-none", issue.tone === "bad" ? "text-bad" : "text-warn")}>
              <AlertTriangle className="size-3.5" />
            </span>
          )}
        </span>
        <span className="truncate text-xs text-muted-foreground">{s.source ?? (s.engine ? s.engine : s.type)}</span>
      </span>
      <span className="hidden w-56 min-w-0 @2xl/list:block">
        {s.domain ? (
          <span {...innerLink((e) => openDomain(e, s))} className={cn("inline-flex max-w-full items-center gap-1 rounded text-sm text-primary hover:underline", innerFocus)}>
            <span className="truncate">{s.domain}</span>
            <ArrowUpRight className="size-3 shrink-0" />
          </span>
        ) : (
          <span className="text-sm text-faint">{s.type === "database" ? "Private network only" : "No domain"}</span>
        )}
      </span>
      <span className="hidden w-32 truncate text-sm text-fg-2 @4xl/list:block">{s.serverName}</span>
      <StatusLabel status={s.status} className="w-24 flex-none text-xs" />
      <span className="hidden w-20 flex-none text-right text-xs text-faint @md/list:block">
        {s.lastDeploy?.status === "waiting" ? <WaitingMark short /> : s.lastDeploy ? <TimeAgo date={s.lastDeploy.createdAt} /> : null}
      </span>
    </Link>
  );
}

const GROUPS: { key: string; label: string }[] = [
  { key: "app", label: "Applications" },
  { key: "database", label: "Databases" },
  { key: "compose", label: "Stacks" },
];

/** Services in their groups, in a fixed order; empty groups are left out. */
function groupServices(services: ServiceCardData[]) {
  const known = new Set<string>(GROUPS.map((g) => g.key));
  return GROUPS.map((g) => ({ key: g.key, label: g.label, services: services.filter((s) => s.type === g.key) }))
    .concat([{ key: "other", label: "Other", services: services.filter((s) => !known.has(s.type)) }])
    .filter((g) => g.services.length);
}

/** Remembers the chosen view; the page reads it on the server, so the first paint is already right. */
const VIEW_COOKIE = "serve-project-view";

export function ProjectView({ project, environments, environment, initialServices, initialKept, view, positions }: Props) {
  const can = useCan();
  const router = useRouter();
  const setView = React.useCallback(
    (v: Props["view"]) => {
      // biome-ignore lint/suspicious/noDocumentCookie: the Cookie Store API is missing in older Safari and Firefox
      document.cookie = `${VIEW_COOKIE}=${v}; path=/; max-age=31536000; samesite=lax`;
      router.replace(`/projects/${project.id}?env=${environment.name}${v === "grid" ? "" : `&view=${v}`}`, { scroll: false });
    },
    [router, project.id, environment.name],
  );
  const { data, mutate } = useSWR<{ services: ServiceCardData[]; kept: KeptData[] }>(`/api/projects/${project.id}/services?env=${environment.id}`, {
    fallbackData: { services: initialServices, kept: initialKept },
    // Status changes arrive as live events; this only catches containers changing on their own.
    refreshInterval: 15_000,
  });
  const services = data?.services ?? initialServices;
  const kept = data?.kept ?? initialKept;
  const newHref = `/projects/${project.id}/new?env=${environment.name}`;
  const { actions: keptActions, dialog: keptDialog } = useKeptActions(project.id, environment.name, can("services.manage"), () => void mutate());
  const groups = project.groupServices ? groupServices(services) : [{ key: "all", label: "", services }];

  return (
    <>
      <PageHeader
        breadcrumbs={[{ label: "Projects", href: "/projects" }, { label: project.name }]}
        title={
          <span className="flex min-w-0 items-center gap-2.5">
            <span className="size-3 flex-none rounded-[4px]" style={{ background: projectColor(project.color) }} />
            <span className="truncate">{project.name}</span>
          </span>
        }
        description={project.description ?? undefined}
        stackActions
        // Phones: the environment sits in the breadcrumb bar, leaving one row of actions.
        crumbActions={
          <div className="sm:hidden">
            <EnvironmentSwitcher project={project} environments={environments} environment={environment} view={view} services={services} onDone={() => void mutate()} />
          </div>
        }
        actions={
          <>
            {/* Shown with no services too, so the row keeps its shape; an empty project shows its empty state in any view. */}
            <ViewToggle view={view} views={["grid", "list", "canvas"]} onChange={setView} />
            <div className="hidden sm:block">
              <EnvironmentSwitcher project={project} environments={environments} environment={environment} view={view} services={services} onDone={() => void mutate()} />
            </div>
            {/* Phones: the view toggle on the left, these on the right. */}
            <div className="ml-auto flex items-center gap-2 sm:ml-0">
              {can("projects.manage") && (
                <Tooltip content="Settings">
                  <Link href={`/projects/${project.id}/settings?env=${environment.name}`} className={buttonVariants({ variant: "secondary", size: "icon" })} aria-label="Settings">
                    <Settings />
                  </Link>
                </Tooltip>
              )}
              {can("services.manage") && (
                <Link href={newHref} className={buttonVariants({ variant: "primary", size: "sm" })}>
                  <Plus /> New service
                </Link>
              )}
            </div>
          </>
        }
      />
      {view === "canvas" && (services.length > 0 || kept.length > 0) ? (
        <div className="mx-auto w-full max-w-[1200px] px-4 pt-6 pb-8 sm:px-8">
          <div className="h-[70dvh] min-h-[380px] overflow-hidden rounded-xl border border-line bg-sunken sm:h-[calc(100dvh-16rem)] sm:min-h-[460px]">
            <ProjectCanvas
              key={environment.id}
              projectId={project.id}
              environmentId={environment.id}
              environmentName={environment.name}
              services={services}
              kept={kept}
              onKeptChange={() => void mutate()}
              saved={positions}
              canManage={can("services.manage")}
            />
          </div>
        </div>
      ) : (
        <PageBody>
          {services.length || kept.length ? (
            <div className="flex flex-col gap-8">
              {groups.map((g) => {
                return (
                  <section key={g.key} className="flex flex-col gap-3">
                    {g.label && (
                      <h2 className="flex items-center gap-2 text-sm font-medium text-fg-2">
                        {g.label}
                        <span className="rounded-md bg-surface-2 px-1.5 py-px text-xs font-medium text-muted-foreground tabular-nums">{g.services.length}</span>
                      </h2>
                    )}
                    {view === "list" ? (
                      <Card className="@container/list divide-y divide-line overflow-hidden">
                        {g.services.map((s) => (
                          <ServiceRow key={s.id} projectId={project.id} s={s} />
                        ))}
                      </Card>
                    ) : (
                      <div className="grid grid-cols-1 gap-4 sm:grid-cols-2 xl:grid-cols-3">
                        {g.services.map((s) => (
                          <ServiceCard key={s.id} projectId={project.id} s={s} />
                        ))}
                      </div>
                    )}
                  </section>
                );
              })}
              <KeptList kept={kept} actions={keptActions} />
              {keptDialog}
            </div>
          ) : (
            <Card>
              <EmptyState
                icon={<Layers3 />}
                title={`Nothing in ${environment.name} yet`}
                description="Deploy from a Git repository or Docker image, add a database, or start a one-click service."
                action={
                  can("services.manage") && (
                    <Link href={newHref} className={buttonVariants({ variant: "primary", size: "sm" })}>
                      <Plus /> New service
                    </Link>
                  )
                }
              />
            </Card>
          )}
        </PageBody>
      )}
    </>
  );
}
