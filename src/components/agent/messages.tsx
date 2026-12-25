"use client";

import * as React from "react";
import { Check, ChevronDown, ChevronRight, Loader2, Minus, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { useConfirm } from "@/components/ui/confirm";
import { showError } from "@/hooks/use-action";
import type { AiCallView, AiMessageView } from "@/lib/ai";
import { cn } from "@/lib/utils";
import { Markdown } from "./markdown";
import { post } from "./use-chat";

type Block =
  | { type: "text" | "note" | "summary"; key: string; text: string }
  | { type: "user"; key: string; text: string; pictures: string[] }
  | { type: "steps"; key: string; calls: AiCallView[] }
  | { type: "card"; key: string; call: AiCallView };

const isCard = (c: AiCallView) => c.status === "pending" || c.status === "denied" || (!!c.preview?.request && !c.preview.request.startsWith("GET "));

/** The conversation as blocks: look-ups that follow each other fold into one list, changes each get their card. */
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

/** The same look-up made again is one line: how often, and its last answer. */
export function sameCalls(calls: AiCallView[]) {
  const out = new Map<string, { call: AiCallView; times: number }>();
  for (const c of calls) {
    const key = JSON.stringify([c.name, c.preview?.title, c.preview?.target, c.preview?.request, c.status === "failed"]);
    out.set(key, { call: c, times: (out.get(key)?.times ?? 0) + 1 });
  }
  return [...out.values()];
}

const stepTitle = (c: AiCallView) => (
  <>
    {c.preview?.title ?? c.name}
    {c.preview?.target && <span className="text-fg"> · {c.preview.target}</span>}
  </>
);

function Output({ text }: { text: string }) {
  return <pre className="scrollbar-thin max-h-72 overflow-auto rounded-lg border bg-sunken p-3 font-mono text-xs leading-relaxed break-words whitespace-pre-wrap">{text}</pre>;
}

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

function Steps({ calls, working }: { calls: AiCallView[]; working: boolean }) {
  const steps = sameCalls(calls);
  const failed = steps.filter((s) => s.call.status === "failed").length;
  const running = working ? calls.find((c) => c.status === "running" || c.status === "allowed") : undefined;
  const now = useSettled(running?.id) ? running : undefined;
  const title = now ? stepTitle(now) : `Did ${steps.length} look-up${steps.length === 1 ? "" : "s"}${failed ? `, ${failed} did not work` : ""}`;
  return (
    <Fold title={title} trailing={now && <StatusIcon status="running" />}>
      <div className="flex flex-col gap-1.5 border-l pl-4">
        {steps.map((s) => (
          <Step key={s.call.id} {...s} />
        ))}
      </div>
    </Fold>
  );
}

function Step({ call, times }: { call: AiCallView; times: number }) {
  return (
    <Fold
      title={stepTitle(call)}
      trailing={
        <>
          {times > 1 && <span className="flex-none tabular-nums">×{times}</span>}
          <StatusIcon status={call.status} />
        </>
      }
    >
      {call.output && <Output text={call.output} />}
    </Fold>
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

  const lines = !!p?.lines.length && (
    <dl className="scrollbar-thin flex max-h-80 flex-col gap-2 overflow-y-auto px-4 py-3 font-mono text-xs leading-relaxed">
      {p.lines.map((l, i) => (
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

  // Done: one line, with the details behind it.
  if (call.status === "done")
    return (
      <Fold title={<span className="font-medium text-fg">{stepTitle(call)}</span>} trailing={<StatusIcon status="done" />}>
        <div className="flex flex-col gap-2.5 border-l pl-4">
          {p?.lines.map((l, i) => (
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
          {call.output && <Output text={call.output} />}
          {!p?.lines.length && !call.output && <span className="text-muted-foreground">Done. It gave no more details.</span>}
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
