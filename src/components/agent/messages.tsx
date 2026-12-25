"use client";

import * as React from "react";
import { Check, ChevronRight, Loader2, Minus, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { useConfirm } from "@/components/ui/confirm";
import { showError } from "@/hooks/use-action";
import type { AiCallView, AiMessageView } from "@/lib/ai";
import { cn } from "@/lib/utils";
import { Markdown } from "./markdown";
import { post } from "./use-chat";

type Block =
  | { type: "user" | "text" | "note" | "summary"; key: string; text: string }
  | { type: "steps"; key: string; calls: AiCallView[] }
  | { type: "card"; key: string; call: AiCallView };

const isCard = (c: AiCallView) => c.status === "pending" || c.status === "denied" || (!!c.preview?.request && !c.preview.request.startsWith("GET "));

/** The conversation as blocks: look-ups that follow each other fold into one list, changes each get their card. */
export function blocksOf(messages: AiMessageView[]): Block[] {
  const out: Block[] = [];
  for (const m of messages) {
    if (m.role !== "assistant") {
      out.push({ type: m.role, key: m.id, text: m.parts.map((p) => (p.type === "tool_call" ? "" : p.text)).join("\n\n") });
      continue;
    }
    let n = 0;
    for (const [i, p] of m.parts.entries()) {
      const key = `${m.id}:${i}`;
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

export function Blocks({ chatId, blocks, working }: { chatId: string; blocks: Block[]; working: boolean }) {
  return blocks.map((b, i) => {
    switch (b.type) {
      case "user":
        return (
          <div key={b.key} className="max-w-[85%] self-end rounded-2xl bg-muted px-3.5 py-2 text-sm leading-relaxed break-words whitespace-pre-wrap">
            {b.text}
          </div>
        );
      case "text":
        return <Markdown key={b.key} text={b.text} />;
      case "note":
        return <Note key={b.key} text={b.text} />;
      case "summary":
        return (
          <Fold key={b.key} title="Earlier messages were summarized, so the AI can go on">
            <div className="border-l pl-4 text-muted-foreground">
              <Markdown text={b.text} />
            </div>
          </Fold>
        );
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
      <div className="flex flex-col gap-2">
        {call.preview?.request && <code className="font-mono text-xs break-all text-muted-foreground">{call.preview.request}</code>}
        {call.output && <Output text={call.output} />}
      </div>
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
        <div className="flex flex-col gap-2">
          {p?.request && <code className="font-mono text-xs break-all text-muted-foreground">{p.request}</code>}
          {lines && <div className="rounded-lg border">{lines}</div>}
          {call.output && <Output text={call.output} />}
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
