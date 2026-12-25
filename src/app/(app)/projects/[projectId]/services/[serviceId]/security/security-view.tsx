"use client";

import * as React from "react";
import useSWR from "swr";
import { ArrowRight, ChevronDown, ShieldCheck } from "lucide-react";
import { useCan, useCannot } from "@/components/permissions";
import { Button } from "@/components/ui/button";
import { Badge, Card, CardHeader, EmptyState, TimeAgo } from "@/components/ui/misc";
import { useAction } from "@/hooks/use-action";
import { byPackage, type PackageFindings, remedy, type ScanCounts, type ScanSeverity, SEVERITIES } from "@/lib/image-scan";
import { cn } from "@/lib/utils";
import { scanImagesNow } from "@/server/actions/services";
import type { ScanView } from "@/server/images/scan";

const TONES: Record<ScanSeverity, "bad" | "warn" | "neutral"> = { critical: "bad", high: "warn", medium: "neutral", low: "neutral", unknown: "neutral" };
const PAGE = 50;

/** "2 critical, 5 high, 11 medium": only the kinds there are. */
function summary(counts: ScanCounts) {
  return SEVERITIES.filter((s) => counts[s])
    .map((s) => `${counts[s]} ${s}`)
    .join(", ");
}

/** Known security holes in what the service runs, one card per image. */
export function SecurityView({ serviceId, running, initial, source }: { serviceId: string; running: boolean; initial: ScanView; source: Parameters<typeof remedy>[0] }) {
  const { data } = useSWR<ScanView>(`/api/services/${serviceId}/scan`, { fallbackData: initial, refreshInterval: (d) => (d?.state ? 3000 : 0) });
  const can = useCan();
  const cannot = useCannot();
  const scan = useAction(() => scanImagesNow(serviceId));
  const { state, images } = data ?? initial;
  const button = (
    <Button
      size="sm"
      variant="secondary"
      loading={scan.pending || !!state}
      disabled={!running || !can("services.deploy")}
      title={cannot("services.deploy") ?? (running ? undefined : "Start the service first")}
      onClick={() => scan.run()}
    >
      {state === "running" ? "Scanning" : state === "pending" ? "Waiting" : "Scan now"}
    </Button>
  );
  if (!images.length)
    return (
      <Card>
        <EmptyState
          icon={<ShieldCheck />}
          title={state ? "The first scan is on its way" : "Not scanned yet"}
          description={running ? "Serve scans after every deploy and once a week." : "The scan looks at the images the service runs. Start it first."}
          action={button}
        />
      </Card>
    );
  return (
    <div className="flex flex-col gap-6">
      {images.map((image, i) => (
        <ImageCard key={image.composeService ?? ""} image={image} newest={remedy(source, image.composeService) === "wait"} action={i === 0 ? button : null} />
      ))}
    </div>
  );
}

function ImageCard({ image, newest, action }: { image: ScanView["images"][number]; newest: boolean; action: React.ReactNode }) {
  const [onlyFixable, setOnlyFixable] = React.useState(false);
  const [shown, setShown] = React.useState(PAGE);
  const packages = React.useMemo(() => byPackage(image.findings), [image.findings]);
  const fixable = packages.filter((p) => p.fixedIn);
  const rows = onlyFixable && fixable.length < packages.length ? fixable : packages;
  return (
    <Card>
      <CardHeader
        title={image.composeService ?? "Image"}
        description={
          <>
            <span className="font-mono text-xs break-all">{image.image}</span>
            <span className="mt-0.5 block">
              {image.counts &&
                (image.findings.length ? `${image.findings.length} known ${image.findings.length === 1 ? "hole" : "holes"}: ${summary(image.counts)}` : "No known security holes")}
              {image.scannedAt && (
                <>
                  {" · scanned "}
                  <TimeAgo date={image.scannedAt} />
                </>
              )}
            </span>
            {newest && image.findings.length > 0 && <span className="mt-0.5 block">You run the newest build. Its maker has to release the fixes.</span>}
          </>
        }
        actions={action}
      />
      {image.error && <p className="border-b px-4 py-3 text-sm text-warn last:border-b-0">The last scan failed. {image.error}</p>}
      {image.findings.length > 0 && (
        <>
          {fixable.length < packages.length && (
            <div className="flex items-center gap-1 border-b px-4 py-2" role="group" aria-label="Show">
              {(
                [
                  [false, `All packages ${packages.length}`],
                  [true, `With a fix ${fixable.length}`],
                ] as const
              ).map(([value, label]) => (
                <button
                  key={label}
                  type="button"
                  aria-pressed={onlyFixable === value}
                  onClick={() => {
                    setOnlyFixable(value);
                    setShown(PAGE);
                  }}
                  className={cn(
                    "h-7 rounded-lg px-2.5 text-sm font-medium transition-colors",
                    onlyFixable === value ? "bg-muted text-foreground" : "text-muted-foreground hover:text-foreground",
                  )}
                >
                  {label}
                </button>
              ))}
            </div>
          )}
          {rows.length ? (
            <ul className="divide-y">
              {rows.slice(0, shown).map((p) => (
                <PackageRow key={`${p.package}|${p.version}|${p.type}`} item={p} />
              ))}
            </ul>
          ) : (
            <p className="px-4 py-6 text-center text-sm text-muted-foreground">None of these has a fix yet.</p>
          )}
          {rows.length > shown && (
            <div className="border-t px-4 py-2 text-center">
              <Button size="sm" variant="ghost" onClick={() => setShown((n) => n + PAGE * 4)}>
                Show more ({rows.length - shown} left)
              </Button>
            </div>
          )}
        </>
      )}
    </Card>
  );
}

function PackageRow({ item }: { item: PackageFindings }) {
  const [open, setOpen] = React.useState(false);
  const listId = React.useId();
  return (
    <li className="px-4 py-2.5 text-sm">
      <div className="flex items-center gap-4">
        <span className="w-18 flex-none">
          <Badge tone={TONES[item.severity]} className="capitalize">
            {item.severity}
          </Badge>
        </span>
        <span className="min-w-0 flex-1">
          <span className="font-medium break-all">{item.package}</span> <span className="text-xs text-muted-foreground">{item.type}</span>
          <span className="flex flex-wrap items-center gap-x-1.5 font-mono text-xs text-muted-foreground">
            <span className="break-all">{item.version}</span>
            {item.fixedIn && (
              <>
                <ArrowRight className="size-3 flex-none" aria-label="fixed in" />
                <span className="break-all text-ok">{item.fixedIn}</span>
              </>
            )}
          </span>
        </span>
        <button
          type="button"
          aria-expanded={open}
          aria-controls={listId}
          onClick={() => setOpen((o) => !o)}
          className="-mr-2 flex h-7 flex-none items-center gap-1 rounded-lg px-2 text-muted-foreground tabular-nums transition-colors hover:bg-muted hover:text-foreground"
        >
          {item.holes.length} {item.holes.length === 1 ? "hole" : "holes"}
          <ChevronDown className={cn("size-3.5 transition-transform", open && "rotate-180")} />
        </button>
      </div>
      {open && (
        <ul id={listId} className="mt-2 grid gap-x-6 gap-y-1 sm:pl-22 @2xl/page:grid-cols-2">
          {item.holes.map((f) => (
            <li key={f.id} className="flex items-baseline justify-between gap-3 text-xs">
              {f.url ? (
                <a href={f.url} target="_blank" rel="noreferrer" className="truncate font-mono hover:underline">
                  {f.id}
                </a>
              ) : (
                <span className="truncate font-mono">{f.id}</span>
              )}
              <span className="flex-none text-muted-foreground capitalize">{f.severity}</span>
            </li>
          ))}
        </ul>
      )}
    </li>
  );
}
