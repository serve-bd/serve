"use client";

import * as React from "react";
import Link from "next/link";
import { Brush, History, Loader2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Badge, Card, CardHeader, EmptyState, TimeAgo } from "@/components/ui/misc";
import { useConfirm } from "@/components/ui/confirm";
import { toast } from "@/components/ui/toast";
import { useAction, showError } from "@/hooks/use-action";
import { runCleanup } from "@/server/actions/server";
import type { CleanupRun } from "@/server/settings";
import type { DockerUsage } from "@/server/system";
import { cn, formatBytes } from "@/lib/utils";

type AutoSettings = {
  cleanupEnabled: boolean;
  cleanupIntervalHours: number;
  cleanupDiskThreshold: number;
  cleanupBuildCacheDays: number;
  cleanupUnusedImages: boolean;
  cleanupUnusedVolumes: boolean;
  cleanupUnusedNetworks: boolean;
};

const triggerLabel: Record<CleanupRun["trigger"], { label: string; tone: "neutral" | "accent" | "warn" }> = {
  schedule: { label: "Scheduled", tone: "neutral" },
  manual: { label: "Manual", tone: "accent" },
  disk: { label: "Low disk", tone: "warn" },
};

function duration(ms: number) {
  return ms < 1000 ? `${ms} ms` : `${(ms / 1000).toFixed(ms < 10_000 ? 1 : 0)} s`;
}

export function CleanupView({
  serverId,
  isInstanceAdmin,
  usage,
  disk,
  history,
  lastAt,
  settings,
}: {
  serverId: string;
  isInstanceAdmin: boolean;
  usage: Promise<DockerUsage>;
  disk: Promise<{ total: number; used: number } | null>;
  history: CleanupRun[];
  lastAt: string | null;
  settings: AutoSettings;
}) {
  const confirm = useConfirm();
  const [waitingSince, setWaitingSince] = React.useState<string | null | undefined>(undefined);
  const start = useAction(runCleanup, { refresh: false });

  // The new run arrives as a live event that refreshes the page; give up if it never comes.
  React.useEffect(() => {
    if (waitingSince === undefined) return;
    const t = setTimeout(() => {
      setWaitingSince(undefined);
      showError("Cleanup is taking longer than expected. Check that the worker is running.");
    }, 90_000);
    return () => clearTimeout(t);
  }, [waitingSince]);

  const latest = history[0];
  React.useEffect(() => {
    if (waitingSince === undefined || !latest || latest.at === waitingSince) return;
    // A new run arrived: stop waiting on the next tick to avoid a synchronous state update.
    const t = setTimeout(() => {
      setWaitingSince(undefined);
      if (latest.error) showError(`Cleanup failed: ${latest.error}`);
      else toast.success(latest.reclaimed > 0 ? `Freed ${formatBytes(latest.reclaimed)}` : "Cleanup finished. Nothing to free.");
    }, 0);
    return () => clearTimeout(t);
  }, [latest, waitingSince]);

  const running = waitingSince !== undefined || start.pending;
  return (
    <>
      <Card>
        <CardHeader
          title="Storage"
          description={<>Disk usage of the data directory and Docker on this server.</>}
          actions={
            <Button
              size="sm"
              variant="primary"
              loading={running}
              onClick={async () => {
                const ok = await confirm({
                  title: "Clean up Docker now?",
                  confirmLabel: "Clean up",
                  description: (
                    <span className="flex flex-col gap-2">
                      <span>This removes:</span>
                      <span className="flex flex-col gap-1 pl-3 text-fg-2">
                        <span>• Dangling images and stopped containers from old deployments</span>
                        <span>
                          • Build cache
                          {settings.cleanupBuildCacheDays > 0
                            ? ` older than ${settings.cleanupBuildCacheDays} day${settings.cleanupBuildCacheDays === 1 ? "" : "s"}`
                            : " (skipped: set to keep)"}
                        </span>
                        <span>• Dangling images on the whole host</span>
                        {settings.cleanupUnusedImages && <span>• Images no container uses (except rollback images)</span>}
                        {settings.cleanupUnusedVolumes && <span>• Anonymous volumes no container uses</span>}
                        {settings.cleanupUnusedNetworks && <span>• Networks no container uses (except Serve&apos;s and joined ones)</span>}
                        <span>• Old jobs, metrics and activity records</span>
                      </span>
                      <span>Volumes and running containers are never touched.</span>
                    </span>
                  ),
                });
                if (!ok) return;
                const since = lastAt;
                const res = await start.run(serverId);
                if (res !== undefined) setWaitingSince(since);
              }}
            >
              <Brush /> Clean up now
            </Button>
          }
        />
        {/* Counting Docker's disk use can take seconds: the page shows at once, the numbers follow. */}
        <React.Suspense fallback={<StorageLoading />}>
          <StorageBody usage={usage} disk={disk} threshold={settings.cleanupDiskThreshold} />
        </React.Suspense>
      </Card>

      <Card>
        <CardHeader
          title="History"
          description={
            <>
              Recent cleanup runs on this server.{" "}
              {isInstanceAdmin ? (
                <>
                  Change the schedule in{" "}
                  <Link href="/settings/advanced" className="text-primary hover:underline">
                    Settings
                  </Link>
                  .
                </>
              ) : (
                "An instance admin can change the schedule."
              )}
            </>
          }
        />
        {history.length === 0 ? (
          <EmptyState icon={<History />} title="No cleanups yet" description="Runs appear here after the first scheduled or manual cleanup." />
        ) : (
          <div className="divide-y divide-line">
            {history.map((r) => (
              <div key={r.at} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-5 py-3 text-sm">
                <Badge tone={r.error ? "bad" : triggerLabel[r.trigger].tone}>{r.error ? "Failed" : triggerLabel[r.trigger].label}</Badge>
                <TimeAgo date={r.at} className="text-fg-2" />
                <span className="ml-auto flex items-center gap-3 tabular-nums">
                  <span className={cn("font-medium", r.reclaimed > 0 ? "text-fg" : "text-muted-foreground")}>
                    {r.reclaimed > 0 ? `${formatBytes(r.reclaimed)} freed` : "Nothing freed"}
                  </span>
                  <span className="text-faint">{duration(r.durationMs)}</span>
                </span>
                {r.error && <p className="w-full truncate text-xs text-bad">{r.error}</p>}
              </div>
            ))}
          </div>
        )}
      </Card>
    </>
  );
}

function StorageLoading() {
  return (
    <div className="flex items-center gap-2 px-5 py-4 text-sm text-muted-foreground">
      <Loader2 className="size-3.5 animate-spin" /> Counting Docker&apos;s disk use…
    </div>
  );
}

function StorageBody({
  usage: usagePromise,
  disk: diskPromise,
  threshold,
}: {
  usage: Promise<DockerUsage>;
  disk: Promise<{ total: number; used: number } | null>;
  threshold: number;
}) {
  const usage = React.use(usagePromise);
  const disk = React.use(diskPromise);
  const percent = disk?.total ? (disk.used / disk.total) * 100 : null;
  const over = percent !== null && percent >= threshold;
  return (
    <>
      {percent !== null && disk && (
        <div className="flex flex-col gap-2 border-b border-line px-5 py-4">
          <div className="flex items-baseline justify-between gap-3 text-sm">
            <span className="text-muted-foreground">Data disk</span>
            <span className="tabular-nums text-fg-2">
              <span className={cn("font-medium", over ? "text-warn" : "text-fg")}>{formatBytes(disk.used)}</span> of {formatBytes(disk.total)} · {Math.round(percent)}%
            </span>
          </div>
          <div className="relative h-2 rounded-full bg-sunken">
            <div className={cn("h-full rounded-full transition-[width]", over ? "bg-warn" : "bg-primary")} style={{ width: `${Math.min(100, percent)}%` }} />
            <div className="absolute -top-1 -bottom-1 w-px bg-fg/50" style={{ left: `${threshold}%` }} title={`Automatic cleanup at ${threshold}%`} />
          </div>
          <p className="text-xs text-faint">
            {over ? "Above the cleanup threshold. " : ""}The marker shows where an automatic cleanup starts ({threshold}%).
          </p>
        </div>
      )}
      {usage.reachable ? (
        <div className="grid grid-cols-2 divide-line @2xl/page:grid-cols-4 sm:divide-x">
          {(
            [
              ["Images", "image", usage.images?.size, usage.images && `${usage.images.count} images · ${usage.images.unused} unused`],
              ["Build cache", "build-cache", usage.buildCache?.size, usage.buildCache && `${usage.buildCache.count} entries`],
              ["Volumes", "volume", usage.volumes?.size, usage.volumes && `${usage.volumes.count} volumes`],
              ["Containers", "container", usage.containers?.size, usage.containers && `${usage.containers.count} containers`],
            ] as const
          ).map(([label, kind, size, sub]) => (
            <div key={label} className="flex min-w-0 flex-col gap-1 px-5 py-4">
              <span className="text-xs text-muted-foreground">{label}</span>
              <span className={cn("text-[18px] font-medium tabular-nums", size == null ? "text-faint" : "text-fg")}>{size == null ? "…" : formatBytes(size)}</span>
              <span
                className="truncate text-xs text-faint"
                title={
                  size == null
                    ? usage.failed.includes(kind)
                      ? "Docker answered with an error. Reload the page to try again."
                      : "Docker took too long to count this. Reload the page to try again."
                    : undefined
                }
              >
                {sub || (usage.failed.includes(kind) ? "Could not count" : "Took too long to count")}
              </span>
            </div>
          ))}
        </div>
      ) : (
        <p className="px-5 py-4 text-sm text-muted-foreground">Docker did not answer on this server. Check that it runs, then reload.</p>
      )}
    </>
  );
}
