"use client";

import { Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import type { ULIMIT_NAMES } from "@/server/deploy/options";
import { ListField } from "./section";

/** A limit as typed: an empty hard limit means the same as the soft one. */
export type UlimitRow = { name: string; soft: string; hard: string };

/** What each limit counts. The ones people set most come first. */
const LIMITS: Record<(typeof ULIMIT_NAMES)[number], string> = {
  nofile: "Open files",
  nproc: "Processes",
  memlock: "Locked memory, bytes",
  core: "Core dump size, bytes",
  stack: "Stack size, bytes",
  cpu: "CPU time, seconds",
  data: "Data segment, bytes",
  fsize: "File size, bytes",
  locks: "File locks",
  msgqueue: "Message queues, bytes",
  nice: "Highest nice priority",
  rss: "Resident memory, bytes",
  rtprio: "Realtime priority",
  rttime: "Realtime CPU, microseconds",
  sigpending: "Pending signals",
};
const NAMES = Object.keys(LIMITS) as (keyof typeof LIMITS)[];

export const ulimitRows = (limits: { name: string; soft: number; hard: number }[]): UlimitRow[] =>
  limits.map((u) => ({ name: u.name, soft: String(u.soft), hard: u.hard === u.soft ? "" : String(u.hard) }));

/** The rows as numbers. An empty soft limit is NaN, so the server refuses it instead of setting 0. */
export const ulimitValues = (rows: UlimitRow[]) =>
  rows.map((r) => {
    const soft = r.soft.trim() ? Number(r.soft) : Number.NaN;
    return { name: r.name, soft, hard: r.hard.trim() ? Number(r.hard) : soft };
  });

const wholeNumber = (v: string) => v.replace(/[^\d-]/g, "");

export function UlimitEditor({ value, onChange }: { value: UlimitRow[]; onChange: (next: UlimitRow[]) => void }) {
  const used = new Set(value.map((r) => r.name));
  const next = NAMES.find((n) => !used.has(n));
  const patch = (i: number, p: Partial<UlimitRow>) => onChange(value.map((r, j) => (j === i ? { ...r, ...p } : r)));
  const columns = "grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)_minmax(0,1fr)_32px] items-center gap-2";
  return (
    <ListField
      label="Resource limits"
      description="Ulimits, such as how many files the app can open. Without any, Docker's defaults apply."
      addLabel="Add limit"
      onAdd={next && (() => onChange([...value, { name: next, soft: "", hard: "" }]))}
    >
      {value.length > 0 && (
        <div className="flex flex-col gap-2">
          <div aria-hidden className={`${columns} text-xs text-muted-foreground`}>
            <span>Limit</span>
            <span>Soft</span>
            <span>Hard</span>
          </div>
          {value.map((row, i) => (
            <div key={row.name} className={columns}>
              <Select
                aria-label="Limit"
                value={row.name}
                onValueChange={(name) => patch(i, { name })}
                options={NAMES.filter((n) => n === row.name || !used.has(n)).map((n) => ({ value: n, label: n, description: LIMITS[n] }))}
                className="font-mono text-xs"
              />
              <Input
                aria-label={`${row.name} soft limit`}
                required
                value={row.soft}
                onChange={(e) => patch(i, { soft: wholeNumber(e.target.value) })}
                placeholder={row.name === "nofile" ? "65536" : "1024"}
                className="font-mono text-xs"
              />
              <Input
                aria-label={`${row.name} hard limit`}
                value={row.hard}
                onChange={(e) => patch(i, { hard: wholeNumber(e.target.value) })}
                placeholder={row.soft || "Same as soft"}
                className="font-mono text-xs"
              />
              <Button variant="ghost" size="icon" onClick={() => onChange(value.filter((_, j) => j !== i))} aria-label={`Remove ${row.name}`}>
                <Trash2 />
              </Button>
            </div>
          ))}
          <p className="text-[13px] text-muted-foreground">Use -1 for no limit (not for nofile).</p>
        </div>
      )}
    </ListField>
  );
}
