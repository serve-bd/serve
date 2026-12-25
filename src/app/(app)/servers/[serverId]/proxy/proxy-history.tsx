"use client";

import * as React from "react";
import { ChevronRight, Undo2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { useConfirm } from "@/components/ui/confirm";
import { Card, CardHeader, TimeAgo } from "@/components/ui/misc";
import { useAction } from "@/hooks/use-action";
import type { DiffLine } from "@/lib/line-diff";
import { cn } from "@/lib/utils";
import type { ProxyChange } from "@/server/proxy/history";
import { restoreProxySettings } from "@/server/actions/proxy-kind";

function Diff({ lines }: { lines: DiffLine[] }) {
  return (
    <pre className="scrollbar-thin max-h-96 overflow-auto rounded-lg border border-line bg-sunken py-2 font-mono text-xs leading-relaxed">
      {lines.map((l, i) =>
        l.kind === "skip" ? (
          <div key={i} className="px-3 text-faint">
            … {l.count} unchanged line{l.count === 1 ? "" : "s"}
          </div>
        ) : (
          <div
            key={i}
            className={cn("min-w-fit px-3 whitespace-pre", l.kind === "add" ? "bg-ok-soft text-ok" : l.kind === "remove" ? "bg-bad-soft text-bad" : "text-muted-foreground")}
          >
            {l.kind === "add" ? "+ " : l.kind === "remove" ? "- " : "  "}
            {l.text}
          </div>
        ),
      )}
    </pre>
  );
}

/** Earlier proxy settings of the server: what each change did, and a way back to before it. */
export function ProxyHistoryCard({ serverId, changes, disabled }: { serverId: string; changes: ProxyChange[]; disabled: boolean }) {
  const confirm = useConfirm();
  const [open, setOpen] = React.useState<string | null>(null);
  const [all, setAll] = React.useState(false);
  const restore = useAction(restoreProxySettings);
  if (!changes.length) return null;
  const shown = all ? changes : changes.slice(0, 5);
  return (
    <Card>
      <CardHeader title="Settings history" description="Go back to the settings from before a change." />
      <div className="divide-y divide-line">
        {shown.map((c) => {
          const expanded = open === c.id;
          return (
            <div key={c.id} className="flex flex-col gap-3 px-4 py-3">
              <div className="flex items-center gap-3">
                <button type="button" aria-expanded={expanded} onClick={() => setOpen(expanded ? null : c.id)} className="flex min-w-0 flex-1 items-center gap-2.5 text-left">
                  <ChevronRight className={cn("size-4 flex-none text-muted-foreground transition-transform", expanded && "rotate-90")} />
                  <span className="min-w-0">
                    <span className="block truncate text-sm text-fg">{c.note}</span>
                    <span className="block text-xs text-muted-foreground">
                      {c.by ?? "Someone who left"} · <TimeAgo date={c.at} />
                    </span>
                  </span>
                </button>
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={disabled || restore.pending}
                  aria-label={`Go back to before: ${c.note}`}
                  onClick={async () => {
                    const newer = changes.indexOf(c);
                    if (
                      await confirm({
                        title: "Go back to before this change?",
                        description: `${newer ? `This also undoes the ${newer === 1 ? "newer change" : `${newer} newer changes`}. ` : ""}The proxy checks the settings first and may restart for a moment. This is added to the history, so you can undo it.`,
                        confirmLabel: "Go back",
                      })
                    )
                      restore.run(serverId, c.id);
                  }}
                >
                  <Undo2 /> <span className="hidden sm:inline">Go back</span>
                </Button>
              </div>
              {expanded && <Diff lines={c.diff} />}
            </div>
          );
        })}
      </div>
      {!all && changes.length > shown.length && (
        <div className="border-t border-line px-4 py-2.5">
          <Button size="sm" variant="ghost" onClick={() => setAll(true)}>
            Show all {changes.length} changes
          </Button>
        </div>
      )}
    </Card>
  );
}
