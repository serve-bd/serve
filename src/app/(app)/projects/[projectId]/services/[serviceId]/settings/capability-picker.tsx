"use client";

import * as React from "react";
import { Checkbox } from "@/components/ui/checkbox";
import type { CAPABILITIES, DROP_CAPABILITIES } from "@/server/deploy/options";

type Capability = Exclude<(typeof CAPABILITIES)[number] | (typeof DROP_CAPABILITIES)[number], "ALL">;

/** What each Linux capability lets a process do. */
const MEANING: Record<Capability, string> = {
  AUDIT_WRITE: "Write to the kernel audit log",
  CHOWN: "Change the owner of any file",
  DAC_OVERRIDE: "Read and write files without permission",
  FOWNER: "Change permissions of files it does not own",
  FSETID: "Keep setuid and setgid bits on changed files",
  IPC_LOCK: "Lock memory so it never moves to swap",
  KILL: "Stop processes of other users",
  MKNOD: "Create device files",
  NET_ADMIN: "Change network settings, routes and firewall rules",
  NET_BIND_SERVICE: "Listen on ports below 1024",
  NET_RAW: "Send raw packets, like ping",
  SETFCAP: "Give capabilities to files",
  SETGID: "Switch to another group",
  SETPCAP: "Change its own capabilities",
  SETUID: "Switch to another user",
  SYS_ADMIN: "Mount disks and other admin tasks",
  SYS_CHROOT: "Change its root folder",
  SYS_NICE: "Raise the priority of processes",
  SYS_PTRACE: "Inspect and debug other processes",
  SYS_RESOURCE: "Go over resource limits",
  SYS_TIME: "Change the server's clock",
};

/** Linux capabilities as a checklist that says what each one does. */
export function CapabilityPicker<T extends Capability>({
  label,
  description,
  all,
  value,
  onChange,
}: {
  label: string;
  description: string;
  all: readonly T[];
  value: string[];
  onChange: (v: string[]) => void;
}) {
  const id = React.useId();
  return (
    <div role="group" aria-labelledby={id} className="@container flex flex-col gap-3">
      <div id={id} className="flex flex-col gap-0.5">
        <span className="text-sm font-medium text-fg">{label}</span>
        <span className="text-[13px] leading-normal text-muted-foreground">{description}</span>
      </div>
      <div className="grid grid-cols-1 gap-x-6 gap-y-3 @lg:grid-cols-2">
        {all.map((cap) => (
          <label key={cap} className="flex items-start gap-2.5">
            <Checkbox className="mt-0.5" checked={value.includes(cap)} onCheckedChange={(on) => onChange(on ? [...value, cap] : value.filter((c) => c !== cap))} />
            <span className="flex min-w-0 flex-col gap-0.5">
              <span className="text-[13px] leading-snug text-fg">{MEANING[cap]}</span>
              <span className="font-mono text-xs text-muted-foreground">{cap}</span>
            </span>
          </label>
        ))}
      </div>
    </div>
  );
}
