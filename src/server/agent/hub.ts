import type { AiMessageView, AiStatus } from "@/lib/ai";

/** What an open chat page gets while the agent works. */
export type AgentEvent =
  | { type: "live"; kind: "text" | "note"; text: string }
  /** A saved message, new or changed. The live text it replaces is over. */
  | { type: "message"; message: AiMessageView }
  | { type: "title"; title: string }
  | { type: "state"; status: AiStatus; error: string | null; tokens: number; cost: number | null };

type Run = { abort: AbortController; live: { kind: "text" | "note"; text: string }[] };

// ponytail: one Serve process, like its other live parts. A second one would need Postgres for this.
const g = globalThis as unknown as { serveAgent?: { runs: Map<string, Run>; listeners: Map<string, Set<(e: AgentEvent) => void>> } };
const hub = (g.serveAgent ??= { runs: new Map(), listeners: new Map() });

/** Claims a chat for one run; null when it already has one. */
export function beginRun(chatId: string): Run | null {
  if (hub.runs.has(chatId)) return null;
  const run: Run = { abort: new AbortController(), live: [] };
  hub.runs.set(chatId, run);
  return run;
}
export const endRun = (chatId: string) => void hub.runs.delete(chatId);
export const isRunning = (chatId: string) => hub.runs.has(chatId);
export const stopRun = (chatId: string) => hub.runs.get(chatId)?.abort.abort();

/** Text written since the last saved message, for a page that opens in the middle. */
export const liveText = (chatId: string): Run["live"] => hub.runs.get(chatId)?.live ?? [];

export function emit(chatId: string, e: AgentEvent) {
  const run = hub.runs.get(chatId);
  if (run && e.type === "live") {
    const last = run.live.at(-1);
    if (last?.kind === e.kind) last.text += e.text;
    else run.live.push({ kind: e.kind, text: e.text });
  } else if (run && e.type === "message") run.live = [];
  for (const fn of hub.listeners.get(chatId) ?? []) fn(e);
}

export function listen(chatId: string, fn: (e: AgentEvent) => void) {
  const set = hub.listeners.get(chatId) ?? new Set();
  hub.listeners.set(chatId, set.add(fn));
  return () => {
    set.delete(fn);
    if (!set.size && hub.listeners.get(chatId) === set) hub.listeners.delete(chatId);
  };
}
