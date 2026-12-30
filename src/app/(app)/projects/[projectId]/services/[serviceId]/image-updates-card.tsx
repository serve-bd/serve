"use client";

import Link from "next/link";
import { ArrowUpCircle } from "lucide-react";
import { Button } from "@/components/ui/button";
import { useCan, useCannot } from "@/components/permissions";
import { useAction } from "@/hooks/use-action";
import { useRouter } from "@/hooks/use-router";
import type { ImageCheck } from "@/server/db/schema";
import { checkImageUpdatesNow, updateServiceImages } from "@/server/actions/services";
import { buildNote } from "@/lib/image-versions";
import { cn } from "@/lib/utils";

/**
 * A strip at the top of the overview when the registry has something newer for an image the
 * service runs: a newer build of the same tag (fixes, or for latest a new version) is one click away; a newer
 * version on the same line is written into the stack's file by the same button; a bigger step is
 * only named, since it can need changes. Nothing new: nothing shown.
 */
export function ImageUpdatesCard({
  serviceId,
  base,
  check,
  isDatabase,
  className,
}: {
  serviceId: string;
  base: string;
  check: ImageCheck | null;
  isDatabase: boolean;
  className?: string;
}) {
  const router = useRouter();
  const can = useCan();
  const cannot = useCannot();
  const update = useAction(() => updateServiceImages(serviceId), { onSuccess: (d) => router.push(`${base}/deployments/${d.deploymentId}`) });
  const recheck = useAction(() => checkImageUpdatesNow(serviceId));
  const builds = check?.images.filter((i) => i.newerBuild) ?? [];
  const small = check?.images.filter((i) => i.smallUpdate) ?? [];
  const versions = check?.images.filter((i) => i.newerVersion && i.newerVersion !== i.smallUpdate) ?? [];
  const canUpdate = builds.length > 0 || small.length > 0;
  // A small version is written into the stack's compose file.
  const need = small.length ? "services.manage" : "services.deploy";
  if (!canUpdate && !versions.length) return null;
  const name = (i: ImageCheck["images"][number]) => (i.composeService ? `${i.composeService} (${i.ref})` : i.ref);
  const deny = cannot("services.deploy");
  return (
    <div className={cn("flex flex-wrap items-center gap-x-4 gap-y-2 rounded-xl border border-line bg-surface px-4 py-3 text-sm", className)}>
      <ArrowUpCircle className={cn("size-4 flex-none", canUpdate ? "text-warn" : "text-muted-foreground")} />
      <div className="flex min-w-0 flex-1 basis-56 flex-col gap-0.5">
        {[...new Set(builds.map(buildNote))].map((note) => (
          <p key={note} className="text-fg">
            Newer build of{" "}
            <span className="font-mono text-xs">
              {builds
                .filter((i) => buildNote(i) === note)
                .map(name)
                .join(", ")}
            </span>
            <span className="text-muted-foreground"> · {note}</span>
          </p>
        ))}
        {small.map((i) => (
          <p key={name(i)} className="text-fg">
            Small update <span className="font-mono text-xs">{i.smallUpdate}</span> for <span className="font-mono text-xs">{name(i)}</span>
          </p>
        ))}
        {versions.length > 0 && (
          <p className="text-muted-foreground">
            {versions.map((i) => (
              <span key={name(i)} className="mr-3">
                Version <span className="font-mono text-xs text-fg-2">{i.newerVersion}</span> of {name(i)} is out
              </span>
            ))}
            {isDatabase && (
              <Link href={`${base}/settings/details`} className="text-primary hover:underline">
                Change version
              </Link>
            )}
          </p>
        )}
      </div>
      <div className="flex flex-none items-center gap-2">
        <Button size="sm" variant="ghost" loading={recheck.pending} disabled={!can("services.deploy")} title={deny} onClick={() => recheck.run()}>
          Check again
        </Button>
        {canUpdate && (
          <Button size="sm" variant="primary" loading={update.pending} disabled={!can("services.deploy") || !can(need)} title={deny ?? cannot(need)} onClick={() => update.run()}>
            Update image
          </Button>
        )}
      </div>
    </div>
  );
}
