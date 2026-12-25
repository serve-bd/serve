"use client";

import * as React from "react";
import Link from "next/link";
import { CircleAlert, ChevronDown, CircleCheck, Clock, Loader2, SkipForward } from "lucide-react";
import { Badge, Card, CardHeader, EmptyState, TimeAgo } from "@/components/ui/misc";
import { everyLabel, JOB_LABELS, SCHEDULER_LABELS } from "@/lib/jobs";
import { cn } from "@/lib/utils";

type Scheduler = {
  name: string;
  intervalMs: number;
  lastStartedAt: string | null;
  lastFinishedAt: string | null;
  lastDurationMs: number | null;
  lastError: string | null;
  lastFailedAt: string | null;
  runs: number;
  failures: number;
  skipped: number;
  lastSkippedAt: string | null;
};

type JobRow = {
  id: string;
  type: string;
  status: string;
  runAt: string;
  lockedAt: string | null;
  createdAt: string;
  finishedAt: string | null;
  error: string | null;
  attempts: number;
  subject: { name: string; href: string } | null;
};

const duration = (ms: number | null) => (ms === null ? "" : ms < 1000 ? `${ms} ms` : ms < 60_000 ? `${(ms / 1000).toFixed(1)} s` : `${Math.round(ms / 60_000)} min`);
const when = (iso: string) => new Date(iso).toLocaleString();
const label = (type: string) => JOB_LABELS[type] ?? type;

export function JobsView({
  heartbeat,
  schedulers,
  active,
  failed,
  done,
}: {
  heartbeat: string | null;
  schedulers: Scheduler[];
  active: JobRow[];
  failed: JobRow[];
  done: { type: string; count: number }[];
}) {
  const workerUp = !!heartbeat && Date.now() - new Date(heartbeat).getTime() < 90_000;
  const failing = schedulers.filter((s) => s.lastError);
  const running = active.filter((j) => j.status === "running");
  const waiting = active.filter((j) => j.status !== "running");
  const doneTotal = done.reduce((n, d) => n + d.count, 0);
  const [allFailed, setAllFailed] = React.useState(false);

  return (
    <div className="flex min-w-0 flex-1 flex-col gap-6">
      <Card>
        <CardHeader
          title="Background work"
          description={
            workerUp ? (
              <>
                The worker is running (last seen <TimeAgo date={heartbeat} />
                ). {failing.length ? `${failing.length} scheduler${failing.length === 1 ? "" : "s"} failed on the last run.` : "Every scheduler's last run went well."}
              </>
            ) : (
              <span className="text-bad">
                The worker has not reported in
                {heartbeat ? (
                  <>
                    {" "}
                    since <TimeAgo date={heartbeat} />
                  </>
                ) : (
                  ""
                )}
                : nothing below runs until it is back.
              </span>
            )
          }
        />
        <div className="grid grid-cols-2 gap-px border-t border-line bg-line @2xl/page:grid-cols-4">
          {[
            { label: "Running now", value: running.length },
            { label: "Waiting", value: waiting.length },
            { label: "Done, last 24 h", value: doneTotal },
            { label: "Failed, last 7 days", value: failed.length, bad: failed.length > 0 },
          ].map((f) => (
            <div key={f.label} className="flex flex-col gap-0.5 bg-surface px-5 py-3">
              <span className={cn("text-xl font-medium tabular-nums", f.bad ? "text-bad" : "text-fg")}>{f.value}</span>
              <span className="text-xs text-muted-foreground">{f.label}</span>
            </div>
          ))}
        </div>
      </Card>

      <Card className="overflow-hidden">
        <CardHeader title="Schedulers" description="Work the worker repeats on its own. A run that is still going when the next is due skips that one. Click one for details." />
        {schedulers.length === 0 ? (
          <p className="border-t border-line px-5 py-4 text-sm text-muted-foreground">No runs recorded yet. They show up a minute after the worker starts.</p>
        ) : (
          <ul className="divide-y divide-line border-t border-line">
            {[...failing, ...schedulers.filter((s) => !s.lastError)].map((s) => (
              <SchedulerItem key={s.name} scheduler={s} workerUp={workerUp} />
            ))}
          </ul>
        )}
      </Card>

      <Card className="overflow-hidden">
        <CardHeader title="Queue" description="Jobs running now and waiting to run: deployments, backups, tasks and more." />
        {active.length === 0 ? (
          <p className="border-t border-line px-5 py-4 text-sm text-muted-foreground">Nothing running or waiting.</p>
        ) : (
          <ul className="divide-y divide-line border-t border-line">
            {[...running, ...waiting].map((j) => (
              <JobItem key={j.id} job={j} />
            ))}
          </ul>
        )}
      </Card>

      <Card className="overflow-hidden">
        <CardHeader title="Failed jobs" description="The last 7 days, newest first." />
        {failed.length === 0 ? (
          <EmptyState icon={<CircleCheck />} title="No failures" description="Every job of the last 7 days finished." />
        ) : (
          <>
            <ul className="divide-y divide-line border-t border-line">
              {(allFailed ? failed : failed.slice(0, 10)).map((j) => (
                <JobItem key={j.id} job={j} />
              ))}
            </ul>
            {failed.length > 10 && (
              <button type="button" onClick={() => setAllFailed((v) => !v)} className="w-full border-t border-line px-5 py-2.5 text-left text-sm text-primary hover:bg-hover">
                {allFailed ? "Show the newest 10" : `Show all ${failed.length}`}
              </button>
            )}
          </>
        )}
      </Card>

      {done.length > 0 && (
        <p className="text-xs text-muted-foreground">
          Done in the last 24 hours:{" "}
          {done
            .sort((a, b) => b.count - a.count)
            .map((d) => `${label(d.type)} ${d.count}`)
            .join(" · ")}
        </p>
      )}
    </div>
  );
}

/** A run in progress: ticks were left out for it since the last one ended (a stopped worker leaves old skips behind). */
function stillRunning(s: Scheduler) {
  if (!s.lastSkippedAt) return false;
  const skipped = new Date(s.lastSkippedAt).getTime();
  return skipped > new Date(s.lastFinishedAt ?? 0).getTime() && Date.now() - skipped < s.intervalMs + 60_000;
}

function SchedulerItem({ scheduler: s, workerUp }: { scheduler: Scheduler; workerUp: boolean }) {
  const [open, setOpen] = React.useState(false);
  const running = workerUp && stillRunning(s);
  const facts: [string, React.ReactNode][] = [
    ["Now", running ? `Running. The next run starts when this one ends, or after an hour.` : workerUp ? "Waiting for the next run" : "The worker is not running"],
    ["Last finished run", s.lastStartedAt ? `${when(s.lastStartedAt)}, took ${duration(s.lastDurationMs)}` : "None yet"],
    ["Result", !s.lastStartedAt ? "None yet" : s.lastError ? "Failed" : "Went well"],
    ["Last failure", s.lastFailedAt ? when(s.lastFailedAt) : "Never"],
    ["Last skipped", s.lastSkippedAt ? `${when(s.lastSkippedAt)}, the run before it was still going` : "Never"],
    ["Total", `${s.runs} runs, ${s.failures} failed, ${s.skipped} skipped`],
  ];
  return (
    <li className={cn(s.lastError && "bg-bad-soft/40")}>
      <button type="button" aria-expanded={open} onClick={() => setOpen((v) => !v)} className="flex w-full flex-col gap-1 px-5 py-3 text-left hover:bg-hover">
        <span className="flex w-full flex-wrap items-center gap-x-3 gap-y-1">
          {running ? (
            <Loader2 className="size-4 flex-none animate-spin text-info" />
          ) : s.lastError ? (
            <CircleAlert className="size-4 flex-none text-bad" />
          ) : (
            <CircleCheck className="size-4 flex-none text-ok" />
          )}
          <span className="text-sm font-medium text-fg">{SCHEDULER_LABELS[s.name] ?? s.name}</span>
          <span className="text-xs text-muted-foreground">{everyLabel(s.intervalMs)}</span>
          <span className="ml-auto flex flex-wrap items-center gap-x-3 text-xs text-muted-foreground">
            {running ? (
              <span className="text-info">running now</span>
            ) : (
              s.lastStartedAt && (
                <span>
                  last <TimeAgo date={s.lastStartedAt} />
                  {s.lastDurationMs !== null && ` · ${duration(s.lastDurationMs)}`}
                </span>
              )
            )}
            <span className="tabular-nums">{s.runs} runs</span>
            {s.failures > 0 && <span className="text-bad tabular-nums">{s.failures} failed</span>}
            {s.skipped > 0 && (
              <span className="inline-flex items-center gap-1 text-warn tabular-nums">
                <SkipForward className="size-3" /> {s.skipped} skipped
              </span>
            )}
            <ChevronDown className={cn("size-4 flex-none transition-transform", open && "rotate-180")} />
          </span>
        </span>
        {s.lastError && <span className="pl-7 font-mono text-xs leading-relaxed break-words text-bad">{s.lastError}</span>}
      </button>
      {open && (
        <dl className="grid gap-x-6 gap-y-1.5 px-5 pb-4 pl-12 text-xs @xl/page:grid-cols-[max-content_1fr]">
          {facts.map(([k, v]) => (
            <React.Fragment key={k}>
              <dt className="text-muted-foreground">{k}</dt>
              <dd className="text-fg">{v}</dd>
            </React.Fragment>
          ))}
        </dl>
      )}
    </li>
  );
}

function JobItem({ job }: { job: JobRow }) {
  const due = job.status === "pending" && new Date(job.runAt).getTime() > Date.now();
  return (
    <li className="flex flex-col gap-1 px-5 py-3">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        {job.status === "running" ? (
          <Loader2 className="size-4 flex-none animate-spin text-info" />
        ) : job.status === "failed" ? (
          <CircleAlert className="size-4 flex-none text-bad" />
        ) : (
          <Clock className="size-4 flex-none text-muted-foreground" />
        )}
        <span className="text-sm font-medium text-fg">{label(job.type)}</span>
        {job.subject && (
          <Link href={job.subject.href} className="min-w-0 truncate text-sm text-primary hover:underline">
            {job.subject.name}
          </Link>
        )}
        {job.attempts > 1 && <Badge>try {job.attempts}</Badge>}
        <span className="ml-auto text-xs text-muted-foreground">
          {job.status === "running" ? (
            <>
              started <TimeAgo date={job.lockedAt ?? job.createdAt} />
            </>
          ) : job.status === "failed" ? (
            <TimeAgo date={job.finishedAt ?? job.createdAt} />
          ) : due ? (
            <>
              due <TimeAgo date={job.runAt} />
            </>
          ) : (
            <>
              waiting since <TimeAgo date={job.createdAt} />
            </>
          )}
        </span>
      </div>
      {job.error && <JobError text={job.error} />}
    </li>
  );
}

/** A long error stays three lines until clicked. */
function JobError({ text }: { text: string }) {
  const [open, setOpen] = React.useState(false);
  return (
    // A div: browsers do not clamp the lines of a button.
    <div
      role="button"
      tabIndex={0}
      onClick={() => setOpen((v) => !v)}
      onKeyDown={(e) => (e.key === "Enter" || e.key === " ") && (e.preventDefault(), setOpen((v) => !v))}
      title={open ? undefined : "Show all of it"}
      className={cn("cursor-pointer pl-7 font-mono text-xs leading-relaxed break-words text-bad", !open && "line-clamp-3")}
    >
      {text.slice(0, 4000)}
    </div>
  );
}
