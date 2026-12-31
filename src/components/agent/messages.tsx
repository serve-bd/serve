"use client";

import * as React from "react";
import { Check, ChevronDown, ChevronRight, Loader2, Minus, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { useConfirm } from "@/components/ui/confirm";
import { CopyButton } from "@/components/ui/misc";
import { showError } from "@/hooks/use-action";
import type { AiCallView, AiMessageView, AiPreview } from "@/lib/ai";
import { cn } from "@/lib/utils";
import { Markdown } from "./markdown";
import { post } from "./use-chat";

type Block =
  | { type: "text" | "note" | "summary"; key: string; text: string }
  | { type: "user"; key: string; text: string; pictures: string[] }
  | { type: "steps"; key: string; calls: AiCallView[] }
  | { type: "card"; key: string; call: AiCallView };

const isLookUp = (c: AiCallView) => !c.preview?.request || c.preview.request.startsWith("GET ");
/** Commands, queries and tests: allowed by the person one by one, and steps on the way to an answer. */
const WORK = /^POST \/.*\/(exec|data\/query|test|check|check-dns|scan|stacks\/plan|serve-json\/validate)(\?|$)/;
/** What stays in sight: questions, changes, and work that failed or was marked as dangerous. */
const isCard = (c: AiCallView) => {
  if (c.status === "pending" || c.status === "denied") return true;
  if (isLookUp(c)) return false;
  return c.status === "failed" || !!c.preview?.danger || !WORK.test(c.preview?.request ?? "");
};

/** The conversation as blocks: steps that follow each other fold into one line, changes each get their card. */
export function blocksOf(messages: AiMessageView[]): Block[] {
  const out: Block[] = [];
  for (const m of messages) {
    if (m.role !== "assistant") {
      const text = m.parts.flatMap((p) => ("text" in p ? [p.text] : [])).join("\n\n");
      if (m.role === "summary") out.push({ type: m.role, key: m.id, text });
      else out.push({ type: m.role, key: m.id, text, pictures: m.parts.flatMap((p) => (p.type === "image" ? [p.id] : [])) });
      continue;
    }
    let n = 0;
    for (const [i, p] of m.parts.entries()) {
      const key = `${m.id}:${i}`;
      if (p.type === "image") continue;
      if (p.type !== "tool_call") {
        if (p.text.trim()) out.push({ type: p.type, key, text: p.text });
        continue;
      }
      const call = m.calls[n++];
      if (!call) continue;
      const last = out.at(-1);
      if (isCard(call)) out.push({ type: "card", key: call.id, call });
      else if (last?.type === "steps") last.calls.push(call);
      else out.push({ type: "steps", key: call.id, calls: [call] });
    }
  }
  return out;
}

/** What the person wrote. `pictures`: their addresses. */
export function UserMessage({ text, pictures }: { text: string; pictures: string[] }) {
  return (
    <div className="flex max-w-[85%] min-w-0 flex-col items-end gap-2 self-end">
      {pictures.length > 0 && (
        <div className="flex flex-wrap justify-end gap-2">
          {pictures.map((src, i) => (
            <a key={i} href={src} target="_blank" rel="noreferrer" className="overflow-hidden rounded-xl border bg-muted transition-opacity hover:opacity-85">
              {/* biome-ignore lint/performance/noImgElement: a private picture, already small. */}
              <img src={src} alt={`Attachment ${i + 1}`} className="h-32 w-44 object-cover object-top" />
            </a>
          ))}
        </div>
      )}
      {text && <div className="max-w-full rounded-2xl bg-muted px-3.5 py-2 text-sm leading-relaxed break-words whitespace-pre-wrap">{text}</div>}
    </div>
  );
}

export function Blocks({ chatId, blocks, working }: { chatId: string; blocks: Block[]; working: boolean }) {
  return blocks.map((b, i) => {
    switch (b.type) {
      case "user":
        return <UserMessage key={b.key} text={b.text} pictures={b.pictures.map((id) => `/api/ai/chats/${chatId}/pictures/${id}`)} />;
      case "text":
        return <Markdown key={b.key} text={b.text} />;
      case "note":
        return <Note key={b.key} text={b.text} />;
      case "summary":
        return <Summary key={b.key} text={b.text} />;
      case "steps":
        return <Steps key={b.key} calls={b.calls} working={working && i === blocks.length - 1} />;
      default:
        return <ChangeCard key={b.key} chatId={chatId} call={b.call} />;
    }
  });
}

export function Note({ text }: { text: string }) {
  return <p className="text-sm leading-relaxed text-muted-foreground">{text}</p>;
}

/** A line that opens. */
function Fold({ title, trailing, defaultOpen, children }: { title: React.ReactNode; trailing?: React.ReactNode; defaultOpen?: boolean; children: React.ReactNode }) {
  const [open, setOpen] = React.useState(!!defaultOpen);
  return (
    <div className="flex min-w-0 flex-col gap-2 text-[13px]">
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
        className="flex min-w-0 items-center gap-1.5 rounded text-left text-muted-foreground transition-colors hover:text-fg"
      >
        <ChevronRight className={cn("size-3.5 flex-none transition-transform", open && "rotate-90")} />
        <span className="min-w-0 truncate">{title}</span>
        {trailing}
      </button>
      {open && <div className="ml-[7px] min-w-0">{children}</div>}
    </div>
  );
}

/** Where the AI's memory starts: a line across the chat. What it still knows opens below. */
function Summary({ text }: { text: string }) {
  const [open, setOpen] = React.useState(false);
  return (
    <div className="flex min-w-0 flex-col gap-3 py-1">
      <div className="flex items-center gap-3 before:h-px before:flex-1 before:bg-border after:h-px after:flex-1 after:bg-border">
        <button
          type="button"
          aria-expanded={open}
          title="The AI goes on from a summary of everything above"
          onClick={() => setOpen(!open)}
          className="flex flex-none items-center gap-1 rounded-md text-xs text-muted-foreground transition-colors hover:text-fg"
        >
          Chat summarized
          <ChevronDown className={cn("size-3.5 transition-transform", open && "rotate-180")} />
        </button>
      </div>
      {open && (
        <div className="scrollbar-thin max-h-96 overflow-y-auto rounded-xl border px-4 py-3 text-muted-foreground">
          <Markdown text={text} />
        </div>
      )}
    </div>
  );
}

function StatusIcon({ status }: { status: AiCallView["status"] }) {
  if (status === "done") return <Check className="size-3.5 flex-none text-ok" aria-label="Done" />;
  if (status === "failed") return <X className="size-3.5 flex-none text-bad" aria-label="Failed" />;
  if (status === "denied") return <Minus className="size-3.5 flex-none text-muted-foreground" aria-label="Not allowed" />;
  return <Loader2 className="size-3.5 flex-none animate-spin text-muted-foreground" aria-label="Working" />;
}

/** The same step made again is one line: how often, and its last answer. */
export function sameCalls(calls: AiCallView[]) {
  const out = new Map<string, { call: AiCallView; times: number }>();
  for (const c of calls) {
    const key = JSON.stringify([c.name, c.preview?.title, c.preview?.target, c.preview?.request, c.preview?.lines, c.status === "failed"]);
    out.set(key, { call: c, times: (out.get(key)?.times ?? 0) + 1 });
  }
  return [...out.values()];
}

/** The command or query a step ran, on one line. */
export const commandOf = (c: AiCallView) =>
  c.preview?.lines
    .find((l) => l.before === undefined && /^(command|sql|query)$/.test(l.key))
    ?.after.replace(/\s+/g, " ")
    .trim();

function Command({ text }: { text: string }) {
  return (
    <span className="font-mono text-xs text-fg">
      <span className="text-muted-foreground" aria-hidden>
        ${" "}
      </span>
      {text}
    </span>
  );
}

const stepTitle = (c: AiCallView) => {
  const command = commandOf(c);
  return (
    <>
      {/* Beside a command there is room for the service only, not its project. */}
      {command && c.preview?.target ? c.preview.target.split(" in ")[0] : (c.preview?.title ?? c.name)}
      {command ? (
        <>
          {" · "}
          <Command text={command} />
        </>
      ) : (
        c.preview?.target && <span className="text-fg"> · {c.preview.target}</span>
      )}
    </>
  );
};

function Output({ text }: { text: string }) {
  return <pre className="scrollbar-thin max-h-72 overflow-auto rounded-lg border bg-sunken p-3 font-mono text-xs leading-relaxed break-words whitespace-pre-wrap">{text}</pre>;
}

type Line = AiPreview["lines"][number];

const CODE = /(^|\.)(command|sql|query|script|content|compose|dockerfile)$/i;
/** A command, a file or a query: reads as code, not as a value in a sentence. */
export const isCodeLine = (l: Line) => l.before === undefined && (CODE.test(l.key) || l.after.trim().includes("\n"));

const words = (key: string) => {
  const text = key.replace(/([a-z])([A-Z])/g, "$1 $2").toLowerCase();
  return text[0].toUpperCase() + text.slice(1);
};

/** Texts that belong together, one under the other in one box: a command and its answer. */
function Panes({ panes }: { panes: { label: string; text: string }[] }) {
  return (
    <div className="flex min-w-0 flex-col divide-y overflow-hidden rounded-lg border bg-sunken">
      {panes.map((p, i) => (
        <div key={i} className="min-w-0">
          <div className="flex items-center justify-between pt-1 pr-1.5 pl-3 text-xs text-muted-foreground">
            {p.label}
            <CopyButton value={p.text} label={`Copy ${p.label.toLowerCase()}`} />
          </div>
          <pre className="scrollbar-thin max-h-72 overflow-auto px-3 pb-3 font-mono text-xs leading-relaxed break-words whitespace-pre-wrap text-fg">{p.text}</pre>
        </div>
      ))}
    </div>
  );
}

/** How the request was made, not what it did. Shown before the person allows it, left out of the finished step. */
const worthALine = (l: Line) => l.before !== undefined || !/^(json|timeoutSeconds)$/.test(l.key);

const codePanes = (lines: Line[]) => lines.filter(isCodeLine).map((l) => ({ label: words(l.key), text: l.after.replace(/\s+$/, "") }));

/** The value, once it has stayed the same for a second: most look-ups are faster, and their names would flash by. */
function useSettled(value: string | undefined) {
  const [settled, setSettled] = React.useState<string>();
  React.useEffect(() => {
    if (!value) return;
    const t = setTimeout(() => setSettled(value), 1000);
    return () => clearTimeout(t);
  }, [value]);
  return value === settled ? value : undefined;
}

type Same = ReturnType<typeof sameCalls>[number];

/** Look-ups in a row, and commands in the same place in a row, belong together. */
export function stepGroups(steps: Same[]) {
  const out: { kind: "look-ups" | "commands" | "step"; target: string | null; steps: Same[] }[] = [];
  for (const s of steps) {
    const target = s.call.preview?.target ?? null;
    const kind = isLookUp(s.call) ? "look-ups" : commandOf(s.call) && target ? "commands" : "step";
    const last = out.at(-1);
    if (last?.kind === kind && kind !== "step" && (kind === "look-ups" || last.target === target)) last.steps.push(s);
    else out.push({ kind, target, steps: [s] });
  }
  return out;
}

const count = (n: number, one: string) => `${n} ${one}${n === 1 ? "" : "s"}`;
const failedOf = (steps: Same[]) => {
  const n = steps.filter((s) => s.call.status === "failed").length;
  return n ? `, ${n} did not work` : "";
};
const lookUpTitle = (steps: Same[]) => `Looked up ${count(steps.length, "thing")}${failedOf(steps)}`;

/** What was looked up, each kind once. */
const looked = (steps: Same[]) => [...new Set(steps.map((s) => (s.call.preview?.title ?? s.call.name).toLowerCase()))].join(", ");

/** Steps on the way to an answer: one quiet line, which says what runs while the agent works. */
function Steps({ calls, working }: { calls: AiCallView[]; working: boolean }) {
  const steps = sameCalls(calls);
  const running = working ? calls.find((c) => c.status === "running" || c.status === "allowed") : undefined;
  const now = useSettled(running?.id) ? running : undefined;
  if (steps.length === 1 && !working) return <Step {...steps[0]} />;
  const groups = stepGroups(steps);
  const onlyLookUps = groups.length === 1 && groups[0].kind === "look-ups";
  const title = now ? stepTitle(now) : onlyLookUps ? lookUpTitle(steps) : `${count(steps.length, "step")}${failedOf(steps)}`;
  return (
    <Fold
      title={title}
      trailing={
        now && (
          <>
            <StatusIcon status="running" />
            <span className="ml-auto flex-none text-xs tabular-nums">step {steps.length}</span>
          </>
        )
      }
    >
      <div className="flex flex-col gap-2 border-l pl-4">
        {groups.map((g) => {
          const lines = g.steps.map((s) => <Step key={s.call.id} {...s} inGroup={g.kind === "commands" && g.steps.length > 1} />);
          if (g.steps.length === 1 || onlyLookUps) return <React.Fragment key={g.steps[0].call.id}>{lines}</React.Fragment>;
          if (g.kind === "commands")
            return (
              <div key={g.steps[0].call.id} className="flex min-w-0 flex-col gap-2 text-[13px] text-muted-foreground">
                <span className="truncate">{g.target}</span>
                {lines}
              </div>
            );
          return (
            <Fold
              key={g.steps[0].call.id}
              title={lookUpTitle(g.steps)}
              trailing={<span className="min-w-0 flex-1 basis-0 truncate pl-4 text-right text-xs opacity-70 max-sm:hidden">{looked(g.steps)}</span>}
            >
              <div className="flex flex-col gap-2 border-l pl-4">{lines}</div>
            </Fold>
          );
        })}
      </div>
    </Fold>
  );
}

function Step({ call, times, inGroup }: Same & { inGroup?: boolean }) {
  const command = commandOf(call);
  return (
    <Fold
      title={inGroup && command ? <Command text={command} /> : stepTitle(call)}
      trailing={
        <>
          {times > 1 && <span className="flex-none tabular-nums">×{times}</span>}
          <StatusIcon status={call.status} />
        </>
      }
    >
      <Details call={call} />
    </Fold>
  );
}

/** What a step sent and got. */
function Details({ call }: { call: AiCallView }) {
  const lines = call.preview?.lines ?? [];
  const code = codePanes(lines);
  const values = lines.filter((l) => !isCodeLine(l) && worthALine(l));
  return (
    <div className="flex flex-col gap-2.5">
      {values.map((l, i) => (
        <div key={i} className="flex min-w-0 flex-wrap items-baseline gap-x-2">
          <span className="text-muted-foreground">{l.key}</span>
          {l.before !== undefined && (
            <>
              <span className="min-w-0 break-words text-muted-foreground line-through">{l.before}</span>
              <span className="text-muted-foreground" aria-hidden>
                →
              </span>
            </>
          )}
          <span className="min-w-0 break-words whitespace-pre-wrap">{l.after}</span>
        </div>
      ))}
      {code.length > 0 ? <Panes panes={[...code, ...(call.output ? [{ label: "Answer", text: call.output }] : [])]} /> : call.output && <Output text={call.output} />}
      {!values.length && !code.length && !call.output && (
        <span className="text-muted-foreground">{call.status === "done" ? "Done. It gave no more details." : "No answer yet."}</span>
      )}
    </div>
  );
}

/** What the agent wants to change. All of it comes from the request Serve will run, not from the AI's words. */
function ChangeCard({ chatId, call }: { chatId: string; call: AiCallView }) {
  const confirm = useConfirm();
  const [sending, setSending] = React.useState<"allow" | "deny" | null>(null);
  const p = call.preview;
  const waiting = call.status === "pending";

  const decide = async (allow: boolean) => {
    let password: string | undefined;
    if (allow && p?.password) {
      const ok = await confirm({
        title: `${p.title}${p.target ? `: ${p.target}` : ""}?`,
        description: "This cannot be undone.",
        confirmLabel: "Delete",
        danger: true,
        password: (v) => {
          password = v;
        },
      });
      if (!ok) return;
    }
    setSending(allow ? "allow" : "deny");
    const res = await post(`/api/ai/chats/${chatId}/calls/${call.id}`, { allow, password });
    setSending(null);
    if (res.error) showError(res.error);
  };

  const code = codePanes(p?.lines ?? []);
  const values = p?.lines.filter((l) => !isCodeLine(l) && (waiting || worthALine(l))) ?? [];
  const lines = values.length > 0 && (
    <dl className="scrollbar-thin flex max-h-80 flex-col gap-2 overflow-y-auto px-4 py-3 font-mono text-xs leading-relaxed">
      {values.map((l, i) => (
        <div key={i} className="grid min-w-0 gap-x-4 sm:grid-cols-[minmax(0,1fr)_minmax(0,3fr)]">
          <dt className="break-words text-muted-foreground">{l.key}</dt>
          <dd className="min-w-0 break-words whitespace-pre-wrap">
            {l.before !== undefined && <span className="block text-bad line-through decoration-bad/50">{l.before}</span>}
            <span className={cn("block", l.before !== undefined && "text-ok")}>{l.after}</span>
          </dd>
        </div>
      ))}
    </dl>
  );

  // Work that failed is often tried again another way: one line too, but in sight.
  if (call.status === "failed" && WORK.test(p?.request ?? ""))
    return (
      <Fold
        title={stepTitle(call)}
        trailing={
          <span className="flex flex-none items-center gap-1 text-bad">
            <StatusIcon status="failed" /> did not work
          </span>
        }
      >
        <div className="border-l pl-4">
          <Details call={call} />
        </div>
      </Fold>
    );

  // Done: one line, with the details behind it.
  if (call.status === "done")
    return (
      <Fold title={<span className="font-medium text-fg">{stepTitle(call)}</span>} trailing={<StatusIcon status="done" />}>
        <div className="border-l pl-4">
          <Details call={call} />
        </div>
      </Fold>
    );

  return (
    <section
      aria-label={p?.title}
      className={cn("flex min-w-0 flex-col divide-y overflow-hidden rounded-xl border text-sm", waiting && "shadow-sm", waiting && p?.danger && "border-destructive/50")}
    >
      <div className={cn("flex items-start gap-3 px-4 py-3", waiting && p?.danger && "bg-bad-soft")}>
        <div className="min-w-0 flex-1">
          <h3 className="font-medium">
            {p?.title ?? call.name}
            {p?.target && <span className="font-normal text-muted-foreground"> · {p.target}</span>}
          </h3>
          {p?.request && <code className="mt-0.5 block font-mono text-xs break-all text-muted-foreground">{p.request}</code>}
        </div>
        {!waiting && (
          <span className="flex flex-none items-center gap-1.5 text-[13px] text-muted-foreground">
            {call.status === "denied" ? "Not allowed" : call.status === "failed" ? "Did not work" : "Running"}
            <StatusIcon status={call.status} />
          </span>
        )}
      </div>
      {code.length > 0 && (
        <div className="px-4 py-3">
          <Panes panes={code} />
        </div>
      )}
      {lines}
      {waiting ? (
        <div className="flex flex-wrap items-center gap-2 px-4 py-3">
          <Button size="sm" variant={p?.danger ? "danger" : "primary"} loading={sending === "allow"} disabled={!!sending} onClick={() => void decide(true)}>
            Allow
          </Button>
          <Button size="sm" loading={sending === "deny"} disabled={!!sending} onClick={() => void decide(false)}>
            Do not allow
          </Button>
          <span className="ml-auto text-xs text-muted-foreground max-sm:hidden">Nothing changes until you allow it</span>
        </div>
      ) : (
        call.output &&
        call.status !== "denied" && (
          <div className="px-4 py-3">
            <Fold title={call.status === "failed" ? "What went wrong" : "Answer"} defaultOpen={call.status === "failed"}>
              <Output text={call.output} />
            </Fold>
          </div>
        )
      )}
    </section>
  );
}
