"use client";

import * as React from "react";
import useSWR from "swr";
import { LogViewer, type LogLine } from "@/components/log-viewer";
import { Select } from "@/components/ui/select";
import { timeAgo } from "@/lib/utils";
import type { RemovedContainerRow } from "@/server/services/removed-containers";

type Row = Omit<RemovedContainerRow, "startedAt" | "removedAt"> & { startedAt: string; removedAt: string };

/** How it ended, in words: "ran until it was replaced" for the usual case of a deploy. */
function ending(c: Row) {
  if (c.oomKilled) return "ran out of memory";
  if (c.exitCode === null) return "ran until Serve removed it";
  return c.exitCode === 0 ? "finished" : `exited with code ${c.exitCode}`;
}

/** A line as Docker gives it, with its timestamp in front. */
export function parseLine(line: string): LogLine {
  const m = /^(\d{4}-\d\d-\d\dT\S+) ?(.*)$/.exec(line);
  return m ? { time: m[1], text: m[2] } : { text: line };
}

/** The last output of containers that are gone: replaced by a deploy, or failed to start. */
export function RemovedLogs({ serviceId, tabs }: { serviceId: string; tabs: React.ReactNode }) {
  const base = `/api/services/${serviceId}/removed-containers`;
  const { data, error } = useSWR<{ containers: Row[] }>(base);
  const [picked, setPicked] = React.useState<string | null>(null);
  const rows = data?.containers ?? [];
  const current = rows.find((c) => c.id === picked) ?? rows[0];
  const log = useSWR<{ logs: string }>(current ? `${base}?id=${encodeURIComponent(current.id)}` : null, { revalidateIfStale: false, revalidateOnFocus: false });
  const lines = React.useMemo(() => (log.data?.logs ?? "").split(/\r?\n/).filter(Boolean).map(parseLine), [log.data]);
  const failed = error || log.error;
  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-3">
        {tabs}
        {rows.length > 0 && (
          <div className="w-full sm:w-96">
            <Select
              aria-label="Removed container"
              value={current.id}
              onValueChange={setPicked}
              options={rows.map((c) => ({ value: c.id, label: c.name, description: `Removed ${timeAgo(c.removedAt)}, ${ending(c)}` }))}
            />
          </div>
        )}
      </div>
      <LogViewer
        key={current?.id}
        lines={lines}
        showTime
        filename={`${current?.name ?? "removed"}.log`}
        emptyText={
          failed
            ? "Could not load the logs."
            : !data || (current && !log.data)
              ? "Loading…"
              : current
                ? "This container wrote no output."
                : "No removed containers yet. When a deploy replaces a container, its last lines are kept here."
        }
        height="calc(100vh - 290px)"
        toolbar={current && <span className="mr-2 hidden text-xs text-white/50 sm:inline">{ending(current)[0].toUpperCase() + ending(current).slice(1)}</span>}
      />
    </div>
  );
}
