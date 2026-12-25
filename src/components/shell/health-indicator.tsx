"use client";

import * as React from "react";
import { AlertTriangle } from "lucide-react";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";

type Issue = { title: string; body: string };

/**
 * Instance problems as a small round button in the bottom-right corner: nothing shows when all
 * is well; a click lists what is wrong.
 */
export function HealthIndicator({ workerOnline, workerOutdated }: { workerOnline: boolean; workerOutdated?: boolean }) {
  const issues: Issue[] = [];
  if (!workerOnline) issues.push({ title: "The worker is not running", body: "Deployments, backups and other jobs wait until it starts." });
  else if (workerOutdated) issues.push({ title: "The worker is running older code", body: "Restart it so deployments use the latest version." });

  // Toasts share the corner: lift them above the button while it shows.
  const visible = issues.length > 0;
  React.useEffect(() => {
    document.documentElement.style.setProperty("--health-pill", visible ? "52px" : "0px");
    return () => document.documentElement.style.setProperty("--health-pill", "0px");
  }, [visible]);

  if (!visible) return null;
  const label = issues.map((i) => i.title).join(", ");
  return (
    <Popover>
      <PopoverTrigger
        aria-label={`Needs attention: ${label}`}
        title={label}
        className="pointer-events-auto flex size-10 flex-none items-center justify-center rounded-full bg-popover text-warn shadow-md ring-1 ring-foreground/10 transition-colors hover:bg-accent"
      >
        <AlertTriangle className="size-4" />
      </PopoverTrigger>
      <PopoverContent side="top" align="end" className="w-[min(20rem,calc(100vw-2rem))]">
        <ul role="status" className="flex flex-col gap-3">
          {issues.map((i) => (
            <li key={i.title} className="flex flex-col gap-0.5 text-sm">
              <span className="font-medium">{i.title}</span>
              <span className="text-muted-foreground">{i.body}</span>
            </li>
          ))}
        </ul>
      </PopoverContent>
    </Popover>
  );
}
