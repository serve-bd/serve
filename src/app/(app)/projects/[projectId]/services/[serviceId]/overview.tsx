"use client";

import { counterRate } from "@/lib/counter-rate";
import * as React from "react";
import Link from "next/link";
import { useRouter } from "@/hooks/use-router";
import useSWR from "swr";
import {
  ArrowUpRight,
  Box,
  ChevronRight,
  Cpu,
  GitBranch,
  GitCommitHorizontal,
  Globe,
  Laptop,
  Lock,
  LockOpen,
  MemoryStick,
  Network,
  Rocket,
  ScrollText,
  Server,
  Timer,
  Users,
  Waypoints,
} from "lucide-react";
import { buttonVariants } from "@/components/ui/button";
import { Badge, Card, CardHeader, CopyField, EmptyState, TimeAgo } from "@/components/ui/misc";
import { StatusLabel } from "@/components/ui/status";
import { Tooltip } from "@/components/ui/tooltip";
import { AreaChart } from "@/components/charts/area-chart";
import { useAction } from "@/hooks/use-action";
import { deployService } from "@/server/actions/services";
import { cn, formatBytes } from "@/lib/utils";
import { useCan, useCannot } from "@/components/permissions";
import type { OverviewData } from "./overview-data";
import { UptimeCard } from "./uptime-card";
import { ImageUpdatesCard } from "./image-updates-card";
import { ContainerDialog } from "./container-dialog";

type Series = { t: number; cpu: number; memory: number; memoryLimit: number; netRx: number | null; netTx: number | null }[];
type Req = { series: { t: number; requests: number; avgMs: number; s5xx: number }[]; totals: { requests: number; errors: number; bytes: number; avgMs: number } };
type Live = {
  status: string;
  containers: {
    server: { id: string; name: string } | null;
    id: string;
    name: string;
    state: string;
    status: string;
    deployment: string | null;
    composeService: string | null;
  }[];
  previews?: {
    id: string;
    pr: number;
    currentDeploymentId: string | null;
    deployments: { id: string; status: string; commitSha: string | null; commitMessage: string | null; branch: string | null; finishedAt: string | null; createdAt: string }[];
    containers: { id: string; name: string; state: string; status: string; deployment: string | null }[];
  }[];
};
type Deployment = OverviewData["recent"][number];

const triggerLabel: Record<string, string> = {
  manual: "Manual",
  push: "Git push",
  webhook: "Webhook",
  api: "API",
  cli: "CLI upload",
  rollback: "Rollback",
  redeploy: "Redeploy",
  create: "Initial deploy",
  "deploy-hook": "Deploy hook",
  preview: "Preview",
};

function duration(d: Deployment) {
  if (!d.startedAt || !d.finishedAt) return null;
  const ms = new Date(d.finishedAt).getTime() - new Date(d.startedAt).getTime();
  // Whole seconds first, so 119.5 s reads "2m 0s", not "1m 60s".
  const s = Math.max(1, Math.round(ms / 1000));
  return s < 60 ? `${s}s` : `${Math.floor(s / 60)}m ${s % 60}s`;
}

/** Web page of a repository from its HTTPS or SSH (git@host:owner/repo) URL; null when it has none. */
function repoWebUrl(repository: string) {
  const web = repository.replace(/^git@([^:]+):/, "https://$1/").replace(/\.git$/, "");
  return /^https?:\/\//.test(web) ? web : null;
}

function compact(n: number) {
  return new Intl.NumberFormat(undefined, { notation: "compact", maximumFractionDigits: 1 }).format(n);
}

function Row({ label, children, mono }: { label: string; children: React.ReactNode; mono?: boolean }) {
  return (
    <div className="flex items-center justify-between gap-4 px-5 py-2.5 text-sm">
      <span className="flex-none text-muted-foreground">{label}</span>
      <span className={cn("min-w-0 truncate text-right text-fg-2", mono && "font-mono text-xs")}>{children}</span>
    </div>
  );
}

function Stat({ icon, label, value, sub, children }: { icon: React.ReactNode; label: string; value: string; sub?: string; children?: React.ReactNode }) {
  return (
    <div className="flex min-w-0 flex-col gap-1 bg-surface px-4 pt-3.5 pb-2">
      <span className="flex items-center gap-1.5 text-xs text-muted-foreground [&_svg]:size-3.5">
        {icon}
        {label}
      </span>
      <span className="text-[18px] font-medium tabular-nums text-fg">{value}</span>
      {/* The line is always there, so every tile's chart starts at the same height. */}
      <span className="truncate text-xs text-faint">{sub || "\u00a0"}</span>
      <div className="mt-auto pt-1">{children}</div>
    </div>
  );
}

export function ServiceOverview({ previewsCard, ...data }: OverviewData & { previewsCard?: React.ReactNode }) {
  const { service, current } = data;
  const router = useRouter();
  const base = `/projects/${data.projectId}/services/${service.id}`;
  const _can = useCan();
  const _cannot = useCannot();
  const { data: live } = useSWR<Live>(`/api/services/${service.id}/live`, { refreshInterval: 5000 });
  const { data: metrics } = useSWR<{ series: Series }>(data.metrics ? `/api/metrics?scope=${service.id}&hours=6` : null, { refreshInterval: 15000 });
  const { data: req } = useSWR<Req>(data.domains.length ? `/api/services/${service.id}/requests?hours=24` : null, { refreshInterval: 30000 });
  const _deploy = useAction(() => deployService(service.id), { onSuccess: (d) => router.push(`${base}/deployments/${d.id}`) });

  const series = metrics?.series ?? [];
  const last = series.at(-1);
  const running = (live?.containers ?? []).filter((c) => c.state === "running" && (!current || !c.deployment || c.deployment === current.id || service.type === "compose"));
  const expected = service.type === "compose" ? Math.max(1, service.composeServiceCount) : (service.replicas || 1) * service.serverCount;
  const memLimit = service.memoryLimit ? service.memoryLimit * 1024 * 1024 : last?.memoryLimit || null;
  // Docker reports a limit (the host's RAM at least) whenever it can measure memory; none means it cannot.
  // Docker on some servers never reports memory (limit 0); judged by the latest point, so a change mid-window shows.
  const memUnknown = series.length > 0 && !series.at(-1)!.memoryLimit;
  const [openContainer, setOpenContainer] = React.useState<{ id: string; name: string; server: { id: string; name: string } | null } | null>(null);
  const rx = counterRate(series, "netRx").map((p) => ({ t: p.t, v: p.v ?? 0 }));
  const lastRx = counterRate(series.slice(-2), "netRx")[0]?.v ?? null;
  const lastTx = counterRate(series.slice(-2), "netTx")[0]?.v ?? null;
  const primary = data.domains.find((d) => d.primary) ?? data.domains[0];

  return (
    <div className="grid grid-cols-1 items-start gap-6 @4xl/page:grid-cols-[minmax(0,1fr)_340px]">
      <ImageUpdatesCard serviceId={service.id} base={base} check={service.imageCheck} isDatabase={false} className="@4xl/page:col-span-2" />
      <ContainerDialog
        serviceId={service.id}
        base={base}
        containerId={openContainer?.id ?? null}
        serverId={openContainer?.server?.id ?? null}
        // An app on several servers names its replicas by server on the Logs page ("<server>:<n>").
        logsContainer={
          openContainer && service.type === "app"
            ? service.serverCount > 1
              ? `${openContainer.server?.id ?? data.server.id}:${openContainer.name.split("-").pop()}`
              : openContainer.name.split("-").pop()
            : null
        }
        consoleTarget={openContainer ? (openContainer.server ? `${openContainer.server.id}:${openContainer.name}` : openContainer.name) : null}
        onOpenChange={(o) => !o && setOpenContainer(null)}
      />
      <div className="@container/col flex min-w-0 flex-col gap-6">
        {/* Current deployment */}
        <Card>
          <CardHeader
            title="Current deployment"
            description={
              current ? (
                <>
                  Live since <TimeAgo date={current.finishedAt ?? current.createdAt} />
                </>
              ) : (
                "Nothing is running yet."
              )
            }
            actions={
              // Deploying lives in the page header; the card only links to the log.
              current && (
                <Link href={`${base}/deployments/${current.id}`} className={buttonVariants({ size: "sm" })}>
                  <ScrollText /> Build log
                </Link>
              )
            }
          />
          {current ? (
            <div className="flex flex-col gap-3 px-5 py-4">
              <div className="flex min-w-0 items-center gap-3.5">
                <span className="flex size-10 flex-none items-center justify-center rounded-xl bg-surface-2 text-fg-2">
                  {current.commitSha ? <GitCommitHorizontal className="size-[18px]" /> : <Box className="size-[18px]" />}
                </span>
                <div className="min-w-0 flex-1">
                  <div className="flex min-w-0 items-center gap-2.5">
                    <p className="truncate text-base font-medium text-fg">
                      {current.commitMessage ||
                        (service.source?.kind === "image"
                          ? service.source.image
                          : service.source?.kind === "dockerfile"
                            ? "Built from the Dockerfile"
                            : service.source?.kind === "upload"
                              ? "Uploaded from the CLI"
                              : service.source?.kind === "compose"
                                ? (service.source.template ?? "Compose stack")
                                : (triggerLabel[current.trigger] ?? "Deployment"))}
                    </p>
                    <StatusLabel status={current.status} kind="deployment" className="flex-none rounded-full bg-surface-2 px-2 py-0.5 text-xs" />
                  </div>
                  <div className="mt-1 flex flex-wrap items-center gap-x-1.5 gap-y-1 text-xs text-muted-foreground">
                    {current.commitSha && (
                      <>
                        {current.commitUrl ? (
                          <a href={current.commitUrl} target="_blank" rel="noreferrer" className="font-mono hover:text-primary">
                            {current.commitSha.slice(0, 7)}
                          </a>
                        ) : (
                          <span className="font-mono">{current.commitSha.slice(0, 7)}</span>
                        )}
                        <span className="text-faint">·</span>
                      </>
                    )}
                    {current.branch && (
                      <>
                        <span className="inline-flex items-center gap-1">
                          <GitBranch className="size-3.5" />
                          {current.branch}
                        </span>
                        <span className="text-faint">·</span>
                      </>
                    )}
                    <span>{triggerLabel[current.trigger] ?? current.trigger}</span>
                    {(current.commitAuthor || current.userName) && (
                      <>
                        <span className="text-faint">·</span>
                        <span>by {current.commitAuthor ?? current.userName}</span>
                      </>
                    )}
                    {duration(current) && (
                      <>
                        <span className="text-faint">·</span>
                        <span className="inline-flex items-center gap-1 tabular-nums">
                          <Timer className="size-3.5" />
                          Built in {duration(current)}
                        </span>
                      </>
                    )}
                  </div>
                </div>
              </div>
              {data.latest && (
                <Link
                  href={`${base}/deployments/${data.latest.id}`}
                  className={cn(
                    "flex items-center gap-2.5 rounded-xl px-3.5 py-2.5 text-sm transition-colors",
                    data.latest.status === "failed" ? "bg-bad-soft text-fg hover:bg-bad-soft/80" : "bg-surface-2 text-fg-2 hover:bg-hover",
                  )}
                >
                  <StatusLabel status={data.latest.status} kind="deployment" className="flex-none text-xs" />
                  <span className="min-w-0 flex-1 truncate">
                    Newer deployment {data.latest.status === "failed" ? "failed" : "in progress"}: {data.latest.commitMessage || triggerLabel[data.latest.trigger] || "Deployment"}
                  </span>
                  <ChevronRight className="size-4 flex-none text-faint" />
                </Link>
              )}
            </div>
          ) : (
            <EmptyState icon={<Rocket />} title="Not deployed yet" description="Deploy to build and start this service." />
          )}
          {(live?.previews ?? []).map((p) => {
            const d = p.deployments.find((x) => x.id === p.currentDeploymentId) ?? p.deployments[0];
            if (!d) return null;
            return (
              <Link
                key={p.id}
                href={`/projects/${data.projectId}/services/${p.id}/deployments/${d.id}`}
                className="flex min-w-0 items-center gap-3 border-t border-line px-5 py-3 transition-colors hover:bg-hover"
              >
                <Badge tone="info" className="flex-none">
                  PR #{p.pr}
                </Badge>
                <span className="min-w-0 flex-1 truncate text-sm text-fg">{d.commitMessage || "Preview"}</span>
                {d.commitSha && <span className="hidden flex-none font-mono text-xs text-muted-foreground sm:inline">{d.commitSha.slice(0, 7)}</span>}
                <StatusLabel status={d.status} kind="deployment" className="flex-none rounded-full bg-surface-2 px-2 py-0.5 text-xs" />
              </Link>
            );
          })}
        </Card>

        {/* Resources */}
        <Card>
          <CardHeader
            title="Resources"
            description={`${running.length} of ${expected} ${service.type === "compose" ? "containers" : `replica${expected === 1 ? "" : "s"}`} running${data.metrics ? " · last 6 hours" : ""}`}
            actions={
              data.metrics ? (
                <Link href={`${base}/metrics`} className={buttonVariants({ size: "sm", variant: "ghost" })}>
                  Metrics <ChevronRight />
                </Link>
              ) : undefined
            }
          />
          {data.metrics && (
            <div className="grid grid-cols-1 gap-px bg-line @xl/col:grid-cols-3">
              <Stat icon={<Cpu />} label="CPU" value={last ? `${last.cpu.toFixed(1)}%` : "—"} sub={service.cpuLimit ? `Limit ${service.cpuLimit} cores` : "No limit"}>
                <AreaChart data={series.map((p) => ({ t: p.t, v: p.cpu }))} format={(v) => `${v.toFixed(1)}%`} height={44} />
              </Stat>
              <Stat
                icon={<MemoryStick />}
                label="Memory"
                value={last && !memUnknown ? formatBytes(last.memory) : "—"}
                sub={memUnknown ? "Not reported by Docker on this server" : memLimit ? `of ${formatBytes(memLimit)}` : "No limit"}
              >
                {memUnknown ? (
                  <div className="h-[44px]" />
                ) : (
                  <AreaChart data={series.map((p) => ({ t: p.t, v: p.memory }))} color="var(--info)" format={(v) => formatBytes(v)} height={44} />
                )}
              </Stat>
              <Stat
                icon={<Network />}
                label="Network in"
                value={lastRx != null ? `${formatBytes(lastRx)}/s` : "—"}
                sub={lastTx != null ? `Out ${formatBytes(lastTx)}/s` : undefined}
              >
                <AreaChart data={rx} color="var(--ok)" format={(v) => `${formatBytes(v)}/s`} height={44} />
              </Stat>
            </div>
          )}
          {(live?.containers.length ?? 0) > 0 && (
            <div className="divide-y divide-line border-t border-line">
              {live!.containers.slice(0, 12).map((c) => (
                <button
                  key={`${c.server?.id ?? ""}:${c.id}`}
                  type="button"
                  onClick={() => setOpenContainer({ id: c.id, name: c.name, server: c.server })}
                  className="group flex w-full items-center gap-3 px-5 py-2.5 text-left text-sm transition-colors hover:bg-hover"
                >
                  <span className={cn("size-1.5 flex-none rounded-full", c.state === "running" ? "bg-ok" : c.state === "restarting" ? "bg-warn" : "bg-idle")} />
                  <span className="min-w-0 flex-1 truncate font-mono text-xs text-fg-2">{c.composeService ?? c.name}</span>
                  {service.serverCount > 1 && <Badge>{c.server?.name ?? data.server.name}</Badge>}
                  <span className="hidden flex-none text-xs text-muted-foreground sm:inline">{c.status}</span>
                  <ChevronRight className="size-3.5 flex-none text-faint transition-colors group-hover:text-muted-foreground" />
                </button>
              ))}
              {(live?.previews ?? []).flatMap((p) =>
                p.containers
                  .filter((c) => c.deployment === p.currentDeploymentId)
                  .map((c) => (
                    <Link
                      key={c.id}
                      href={`/projects/${data.projectId}/services/${p.id}`}
                      className="group flex w-full items-center gap-3 px-5 py-2.5 text-left text-sm transition-colors hover:bg-hover"
                    >
                      <span className={cn("size-1.5 flex-none rounded-full", c.state === "running" ? "bg-ok" : c.state === "restarting" ? "bg-warn" : "bg-idle")} />
                      <span className="min-w-0 flex-1 truncate font-mono text-xs text-fg-2">{c.name}</span>
                      <Badge tone="info">PR #{p.pr}</Badge>
                      <span className="hidden flex-none text-xs text-muted-foreground sm:inline">{c.status}</span>
                      <ChevronRight className="size-3.5 flex-none text-faint transition-colors group-hover:text-muted-foreground" />
                    </Link>
                  )),
              )}
            </div>
          )}
        </Card>

        {data.monitoring.monitor && <UptimeCard summary={data.monitoring} settingsHref={`${base}/settings/monitoring`} />}

        {/* Traffic */}
        {data.domains.length > 0 && (
          <Card>
            <CardHeader
              title="Traffic"
              description="Requests through the proxy in the last 24 hours."
              actions={
                <Link href={`${base}/metrics?tab=traffic`} className={buttonVariants({ size: "sm", variant: "ghost" })}>
                  Requests <ChevronRight />
                </Link>
              }
            />
            <div className="grid grid-cols-1 gap-px bg-line @xl/col:grid-cols-3">
              <Stat icon={<Globe />} label="Requests" value={req ? compact(req.totals.requests) : "—"} sub={req ? `${formatBytes(req.totals.bytes)} sent` : undefined}>
                <AreaChart data={(req?.series ?? []).map((p) => ({ t: p.t, v: p.requests }))} format={(v) => compact(v)} height={44} />
              </Stat>
              <Stat
                icon={<Timer />}
                label="Avg response"
                value={req?.totals.requests ? `${Math.round(req.totals.avgMs)} ms` : "—"}
                sub={req?.totals.requests ? "Average time per request" : "No requests yet"}
              >
                <AreaChart data={(req?.series ?? []).map((p) => ({ t: p.t, v: p.avgMs }))} color="var(--primary)" format={(v) => `${Math.round(v)} ms`} height={44} />
              </Stat>
              <Stat
                icon={<Box />}
                label="Server errors"
                value={req ? compact(req.totals.errors) : "—"}
                sub={req?.totals.requests ? `${((req.totals.errors / req.totals.requests) * 100).toFixed(2)}% of requests` : "5xx answers from the app"}
              >
                <AreaChart data={(req?.series ?? []).map((p) => ({ t: p.t, v: p.s5xx }))} color="var(--bad)" format={(v) => compact(v)} height={44} />
              </Stat>
            </div>
          </Card>
        )}
      </div>

      <div className="flex min-w-0 flex-col gap-6">
        {!data.monitoring.monitor && <UptimeCard summary={data.monitoring} settingsHref={`${base}/settings/monitoring`} />}
        {previewsCard}
        {/* Access */}
        <Card>
          <CardHeader
            title="Access"
            actions={
              <Link href={`${base}/domains`} className={buttonVariants({ size: "sm", variant: "ghost" })}>
                Manage <ChevronRight />
              </Link>
            }
          />
          <div className="flex flex-col gap-3 px-5 py-4">
            {data.domains.length === 0 && data.published.length === 0 && <p className="text-sm text-muted-foreground">No public address yet. Add a domain or a localhost port.</p>}
            {data.domains.map((d) => (
              <a key={d.id} href={`${d.secure ? "https" : "http"}://${d.hostname}`} target="_blank" rel="noreferrer" className="group flex min-w-0 items-center gap-2 text-sm">
                {d.tunnel ? (
                  <Waypoints className="size-3.5 flex-none text-[#f38020]" />
                ) : d.secure ? (
                  <Lock className="size-3.5 flex-none text-ok" />
                ) : (
                  <LockOpen className="size-3.5 flex-none text-muted-foreground" />
                )}
                <span className={cn("min-w-0 truncate group-hover:text-primary", d === primary ? "font-medium text-fg" : "text-fg-2")}>{d.hostname}</span>
                <ArrowUpRight className="size-3.5 flex-none text-faint" />
              </a>
            ))}
            {data.published.map((p) => (
              <a key={`${p.host}/${p.protocol}`} href={p.url ?? undefined} target="_blank" rel="noreferrer" className="group flex items-center gap-2 text-sm">
                <Laptop className="size-3.5 flex-none text-muted-foreground" />
                <span className="font-mono text-xs text-fg-2 group-hover:text-primary">{p.label}</span>
                <span className="text-xs text-faint">
                  → {p.container}/{p.protocol}
                </span>
              </a>
            ))}
            {data.wall && (
              <p className="flex items-center gap-2 text-xs text-muted-foreground">
                <Users className="size-3.5 flex-none" /> {data.wall}: visitors sign in first
              </p>
            )}
            {data.redirects > 0 && (
              <p className="text-xs text-muted-foreground">
                {data.redirects} redirect{data.redirects === 1 ? "" : "s"} to other URLs
              </p>
            )}
            {service.privateAddresses.length > 0 && (
              <div className="space-y-2 border-t border-line pt-3">
                <p className="text-xs text-muted-foreground">
                  Private address{service.privateAddresses.length > 1 ? "es" : ""} · for services in {data.environment}
                </p>
                {service.privateAddresses.map((a) => (
                  <div key={a.address}>
                    {a.name && <p className="mb-1 font-mono text-xs text-faint">{a.name}</p>}
                    <CopyField value={a.address} />
                  </div>
                ))}
              </div>
            )}
          </div>
        </Card>

        {/* Details */}
        <Card>
          <CardHeader title="Details" />
          {/* Only what differs from the defaults: the header shows the status. */}
          <div className="flex flex-col divide-y divide-line">
            <Row label="Server">
              <Link href={`/servers/${data.server.id}`} className="inline-flex items-center gap-1.5 hover:text-primary">
                <Server className="size-3.5" />
                {data.server.name}
              </Link>
            </Row>
            <Row label="Environment">{data.environment}</Row>
            {service.source?.kind === "git" && (
              <>
                <Row label="Repository" mono>
                  {repoWebUrl(service.source.repository) ? (
                    <a href={repoWebUrl(service.source.repository)!} target="_blank" rel="noreferrer" className="hover:text-primary">
                      {repoWebUrl(service.source.repository)!.replace(/^https?:\/\/(www\.)?/, "")}
                    </a>
                  ) : (
                    service.source.repository
                  )}
                </Row>
                <Row label="Branch" mono>
                  {service.source.branch}
                </Row>
                <Row label="Builder">
                  {service.builder === "auto"
                    ? "Auto detect"
                    : service.builder === "dockerfile"
                      ? "Dockerfile"
                      : service.builder === "nixpacks"
                        ? "Nixpacks"
                        : service.builder === "railpack"
                          ? "Railpack"
                          : service.builder === "buildpacks"
                            ? "Cloud Native Buildpacks"
                            : service.builder === "static"
                              ? "Static site"
                              : "—"}
                  {service.rootDir && service.rootDir !== "." && service.rootDir !== "/" ? ` · ${service.rootDir}` : ""}
                </Row>
                {!service.autoDeploy && <Row label="Deploy on push">Off</Row>}
                {!service.isPreview && service.previewsEnabled && <Row label="PR previews">On</Row>}
              </>
            )}
            {service.source?.kind === "image" && (
              <Row label="Image" mono>
                {service.source.image}
              </Row>
            )}
            {service.source?.kind === "dockerfile" && (
              <Row label="Dockerfile" mono>
                {service.source.base ? `FROM ${service.source.base}` : "Saved in Serve"}
              </Row>
            )}
            {service.source?.kind === "upload" && <Row label="Source">Deployed from the CLI</Row>}
            {service.source?.kind === "compose" && (
              <>
                <Row label="Stack">{service.source.template ?? (service.source.mode === "git" ? service.source.path : "Inline compose file")}</Row>
                <Row label="Services">{service.source.services.join(", ") || "—"}</Row>
              </>
            )}
            {service.type === "app" && (
              <>
                {service.port && (
                  <Row label="Port" mono>
                    {service.port}
                  </Row>
                )}
                {(service.replicas > 1 || service.serverCount > 1) && (
                  <Row label="Replicas">{service.serverCount > 1 ? `${service.replicas || 1} on each of ${service.serverCount} servers` : service.replicas}</Row>
                )}
                {service.healthcheckPath && (
                  <Row label="Health check" mono>
                    {service.healthcheckPath}
                  </Row>
                )}
                {service.restartPolicy !== "unless-stopped" && <Row label="Restart">{service.restartPolicy}</Row>}
                {(service.cpuLimit || service.memoryLimit) && (
                  <Row label="Limits">
                    {`${service.cpuLimit ? `${service.cpuLimit} CPU` : ""}${service.cpuLimit && service.memoryLimit ? " · " : ""}${service.memoryLimit ? `${service.memoryLimit} MB` : ""}`}
                  </Row>
                )}
              </>
            )}
            <Row label="Created">
              <TimeAgo date={service.createdAt} />
            </Row>
          </div>
        </Card>

        {/* Configuration */}
        <Card>
          <CardHeader title="Configuration" />
          <div className="grid grid-cols-2 gap-px border-t-0 bg-line">
            {[
              { label: "Variables", value: data.counts.variables, sub: data.counts.shared ? `+ ${data.counts.shared} shared` : "Encrypted", href: `${base}/variables` },
              {
                label: "Domains",
                value: data.domains.length,
                sub: data.published.length ? `+ ${data.published.length} port${data.published.length === 1 ? "" : "s"}` : "Routed by the proxy",
                href: `${base}/domains`,
              },
              { label: "Volumes", value: service.volumes, sub: service.volumes ? "Kept across deploys" : "No persistent data", href: `${base}/settings/storage` },
              { label: "Tasks", value: data.counts.tasks, sub: "Scheduled commands", href: `${base}/tasks` },
            ].map((c) => (
              <Tooltip key={c.label} content={`Open ${c.label.toLowerCase()}`}>
                <Link href={c.href} className="flex flex-col gap-0.5 bg-surface px-4 py-3 transition-colors hover:bg-hover/60">
                  <span className="text-xs text-muted-foreground">{c.label}</span>
                  <span className="text-[18px] font-medium tabular-nums text-fg">{c.value}</span>
                  <span className="truncate text-xs text-faint">{c.sub}</span>
                </Link>
              </Tooltip>
            ))}
          </div>
        </Card>
      </div>
    </div>
  );
}
