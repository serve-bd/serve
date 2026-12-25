import { and, eq } from "drizzle-orm";
import type { AiMode, AiModel, AiPart, AiPreview, AiStatus, AiToolCallPart } from "@/lib/ai";
import { logActivity } from "@/server/activity";
import type { ApiAuth } from "@/server/api-auth";
import { decryptOrNull, encrypt } from "@/server/crypto";
import { db, schema } from "@/server/db";
import { newId } from "@/server/id";
import { agentAuth } from "./access";
import {
  type CallRow,
  callsOf,
  type ChatRow,
  closeCalls,
  connectionOf,
  type MessageRow,
  messagesOf,
  messageView,
  type ProviderRow,
  saveMessage,
  seal,
  settingsOf,
  unseal,
} from "./chats";
import { beginRun, emit, endRun } from "./hub";
import { picturesFor, seesPictures } from "./pictures";
import { SUMMARY_REQUEST } from "./prompt";
import { aiErrorMessage, providerFor } from "./providers";
import type { Answer, Turn } from "./providers/types";
import { previewOf, resolve, runTool } from "./tools";
import { chatUsage, limitReason, recordUsage, spentThisMonth } from "./usage";

/** Requests to the AI in one run. Then it waits for the person: a loop that finds no end costs money. */
const MAX_STEPS = 100;
/** The same call failing this often in a run ends it. */
const MAX_REPEATS = 3;
/** Part of the model's context a chat may fill before it is summarized. */
const FULL = 0.8;
/** About what a large picture counts for. */
const PICTURE_TOKENS = 3000;
/** A new deploy or restart of Serve cut a change off: nobody knows how far it came. */
const CUT_OFF = "Serve restarted while this ran. It may have happened, in whole or in part: check before you do it again.";
const CUT_ANSWER = "This did not run: your answer ended before it was complete.";

/** Ends the run with this text for the person. "interrupted" offers Continue. */
class Pause extends Error {
  constructor(
    message: string,
    public status: "failed" | "interrupted" = "failed",
  ) {
    super(message);
  }
}

async function setState(chatId: string, status: AiStatus, error: string | null = null) {
  await db.update(schema.aiChat).set({ status, error, updatedAt: new Date() }).where(eq(schema.aiChat.id, chatId));
  emit(chatId, { type: "state", status, error, ...(await chatUsage(chatId)) });
}

async function show(message: MessageRow) {
  const calls = await db.select().from(schema.aiToolCall).where(eq(schema.aiToolCall.messageId, message.id)).orderBy(schema.aiToolCall.position);
  emit(message.chatId, { type: "message", message: messageView(message, calls) });
}

const sinceSummary = (messages: MessageRow[]) => messages.slice(Math.max(0, messages.map((m) => m.role).lastIndexOf("summary")));

/** The conversation for the AI: from the last summary on. `raw` answers only go back to the provider and model that wrote them. */
export function turnsFor(messages: MessageRow[], calls: CallRow[], providerId: string, model: string, pictures = new Map<string, string>()): Turn[] {
  return sinceSummary(messages).flatMap((m): Turn[] => {
    const parts = unseal<AiPart[]>(m.content);
    const text = parts.flatMap((p) => ("text" in p ? [p.text] : [])).join("\n\n");
    if (m.role === "summary") return [{ role: "user", text: `[From Serve: a summary of this conversation so far.]\n\n${text}\n\n[Go on from here.]` }];
    // What was sent, with the facts of that moment in front.
    if (m.role === "user") {
      const ids = parts.flatMap((p) => (p.type === "image" ? [p.id] : []));
      const images = ids.flatMap((id) => pictures.get(id) ?? []);
      const left = ids.length - images.length;
      const note = left ? `\n\n[From Serve: ${left} of the pictures the person added here ${left === 1 ? "is" : "are"} not shown to you.]` : "";
      return [{ role: "user", text: (m.raw ? unseal<string>(m.raw) : text) + note, ...(images.length ? { images } : {}) }];
    }
    const mine = calls.filter((c) => c.messageId === m.id);
    const turn: Turn = { role: "assistant", parts, raw: m.raw && m.providerId === providerId && m.model === model ? unseal(m.raw) : null };
    if (!mine.length) return parts.length ? [turn] : [];
    const answers = mine.map((c) => ({ callId: c.callId, name: c.name, output: decryptOrNull(c.output) ?? "This did not run.", isError: c.status !== "done" }));
    return [turn, { role: "tool", answers }];
  });
}

/**
 * Starts work on a chat, unless it is already being worked on. The caller keeps the promise alive
 * (after()): the run goes on when the browser is gone. `compact`: only writes a summary.
 */
export function startRun(chatId: string, request: Request, compact = false): Promise<void> | null {
  const run = beginRun(chatId);
  if (!run) return null;
  // Calls inside Serve carry who asked and from where, never the person's session.
  const headers = new Headers();
  for (const h of ["host", "x-forwarded-host", "x-forwarded-proto", "x-forwarded-for", "x-real-ip", "user-agent"]) {
    const v = request.headers.get(h);
    if (v) headers.set(h, v);
  }
  const inner = new Request(new URL("/", request.url), { headers, signal: run.abort.signal });
  return work(chatId, inner, run.abort.signal, compact).finally(async () => {
    endRun(chatId);
    // Decided in the moment between the run's last look and its end: that click must not be lost.
    if (await undone(chatId).catch(() => false)) await startRun(chatId, request);
  });
}

async function undone(chatId: string) {
  const [chat] = await db.select({ status: schema.aiChat.status }).from(schema.aiChat).where(eq(schema.aiChat.id, chatId));
  return chat?.status === "waiting" && (await ready(chatId));
}

/** Whether a chat that waits for the person has something to do: an allowed call, or nothing left to decide. */
export async function ready(chatId: string) {
  const calls = await callsOf(chatId);
  return calls.some((c) => c.status === "allowed") || !calls.some((c) => c.status === "pending");
}

async function work(chatId: string, request: Request, signal: AbortSignal, compact: boolean) {
  try {
    await setState(chatId, "running");
    // Calls marked as running before this run began were cut off by a restart.
    if ((await closeCalls(chatId, ["running"], "failed", CUT_OFF)).length) for (const m of await messagesOf(chatId)) await show(m);
    const failures = new Map<string, number>();
    const seen = new Set<string>();
    for (let step = 0; ; step++) {
      const [chat] = await db.select().from(schema.aiChat).where(eq(schema.aiChat.id, chatId));
      if (!chat) return;
      // Read again at every step: a role change or a removal counts at once.
      const auth = await agentAuth(chat.organizationId, chat.userId);
      if (!auth) throw new Pause("Your role no longer allows the AI agent.");

      if (compact) {
        await askOnce(chat, auth, request, signal, true);
        return await setState(chatId, "idle");
      }

      if (await runCalls(chat, auth, request, signal, failures, seen)) return await setState(chatId, "waiting");
      if (signal.aborted) return await setState(chatId, "idle");
      if (step >= MAX_STEPS) throw new Pause(`The agent stopped after ${MAX_STEPS} steps.`, "interrupted");

      const message = await askOnce(chat, auth, request, signal);
      if (!message) return await setState(chatId, "idle");
      if (message === "again") continue;
    }
  } catch (e) {
    if (signal.aborted) return void (await setState(chatId, "idle").catch(() => {}));
    if (!(e instanceof Pause)) console.error("[agent]", e);
    await setState(
      chatId,
      compact ? "idle" : e instanceof Pause ? e.status : "failed",
      e instanceof Pause ? e.message : "Something went wrong in Serve. Check the server logs.",
    ).catch((x) => console.error("[agent]", x));
  }
}

/** Runs what may run now: look-ups side by side, allowed changes one after the other. True when a change waits for the person. */
async function runCalls(chat: ChatRow, auth: ApiAuth, request: Request, signal: AbortSignal, failures: Map<string, number>, seen: Set<string>) {
  const calls = await callsOf(chat.id);
  const messages = new Map((await messagesOf(chat.id)).map((m) => [m.id, m]));
  const execute = async (c: CallRow, allowed: boolean) => {
    // The step from allowed to running happens once, whoever asks: a call never runs twice.
    const [mine] = await db
      .update(schema.aiToolCall)
      .set({ status: "running" })
      .where(and(eq(schema.aiToolCall.id, c.id), eq(schema.aiToolCall.status, "allowed")))
      .returning();
    if (!mine) return;
    const message = messages.get(c.messageId)!;
    await show(message);
    const input = unseal<Record<string, unknown>>(mine.input);
    const result = signal.aborted
      ? { ok: false, output: "This did not run: the person pressed Stop." }
      : await resolve({ name: mine.name, input }, auth)
          .then((r) => {
            const path = r.kind === "read" ? r.call.path : null;
            const again = !!path && seen.has(path);
            if (path) seen.add(path);
            return runTool(r, { auth, request, mode: chat.mode, allowed, confirmed: mine.confirmed, again });
          })
          .catch((e: Error) => {
            if (!signal.aborted) console.error("[agent] tool", e);
            return { ok: false, output: signal.aborted ? "The person pressed Stop while this ran. It may have happened in part." : "This failed inside Serve." };
          });
    await db
      .update(schema.aiToolCall)
      .set({ status: result.ok ? "done" : "failed", output: encrypt(result.output) })
      .where(eq(schema.aiToolCall.id, c.id));
    await show(message);
    // Not every action writes to the activity log, but what the agent changed must always be found there.
    if (allowed && result.ok && mine.preview) {
      const p = unseal<AiPreview>(mine.preview);
      await logActivity({
        userId: chat.userId,
        organizationId: chat.organizationId,
        action: "ai.change",
        message: `Allowed the AI agent: ${p.title}${p.target ? ` (${p.target})` : ""}`,
      });
    }
    if (!result.ok) {
      const key = `${mine.name} ${JSON.stringify(input)}`;
      failures.set(key, (failures.get(key) ?? 0) + 1);
    }
  };
  // decidedAt is set when a person allowed it; look-ups are allowed by Serve.
  await Promise.all(calls.filter((c) => c.status === "allowed" && !c.decidedAt).map((c) => execute(c, false)));
  for (const c of calls) if (c.status === "allowed" && c.decidedAt) await execute(c, true);
  if ([...failures.values()].some((n) => n >= MAX_REPEATS)) throw new Pause(`The same step failed ${MAX_REPEATS} times, so the agent stopped.`, "interrupted");
  return (await callsOf(chat.id)).some((c) => c.status === "pending" || c.status === "allowed");
}

/** The chat's connection and model, as the admin has them now. */
function modelOf(chat: ChatRow, provider: ProviderRow | undefined): { provider: ProviderRow; model: AiModel } {
  const model = provider?.enabled ? provider.models.find((m) => m.id === chat.model) : undefined;
  if (!provider || !model) throw new Pause("This chat's model is no longer available. Pick another one.");
  return { provider, model };
}

/** One request to the AI, saved with its tool calls. Null: it is the person's turn. */
async function askOnce(chat: ChatRow, auth: ApiAuth, request: Request, signal: AbortSignal, compact = false): Promise<"again" | null> {
  const [row] = chat.providerId
    ? await db
        .select()
        .from(schema.aiProvider)
        .where(and(eq(schema.aiProvider.id, chat.providerId), eq(schema.aiProvider.organizationId, chat.organizationId)))
    : [];
  const { provider, model } = modelOf(chat, row);
  const { monthlyLimit } = await settingsOf(chat.organizationId);
  const over = limitReason(monthlyLimit, monthlyLimit === null ? 0 : await spentThisMonth(chat.organizationId), model);
  if (over) throw new Pause(over);

  const messages = await messagesOf(chat.id);
  const added = seesPictures(provider.kind, model)
    ? sinceSummary(messages).flatMap((m) => (m.role === "user" ? unseal<AiPart[]>(m.content).flatMap((p) => (p.type === "image" ? [p.id] : [])) : []))
    : [];
  const pictures = await picturesFor(chat.id, added);
  const turns = turnsFor(messages, await callsOf(chat.id), provider.id, model.id, pictures);
  // The last answer was cut at its length and has no tool to answer: the AI needs a word from this side.
  if (!compact && turns.at(-1)?.role === "assistant") turns.push({ role: "user", text: "[From Serve: the person pressed Continue. Go on where you stopped.]" });

  // ponytail: about 4 characters a token. Good enough to stop in time, since the summary starts at 80%.
  const size =
    (chat.system.length + JSON.stringify(chat.tools).length + JSON.stringify(turns, (k, v) => (k === "images" ? undefined : v)).length) / 4 + pictures.size * PICTURE_TOKENS;
  const summarize = compact || (size > model.context * FULL && turns.length > 2);
  if (summarize) turns.push({ role: "user", text: SUMMARY_REQUEST });

  let written = "";
  let answer: Answer;
  try {
    answer = await providerFor(connectionOf(provider)).ask({ model, system: chat.system, tools: chat.tools, turns, chatId: chat.id, signal }, (d) => {
      if (d.type === "text") written += d.text;
      if (!summarize) emit(chat.id, { type: "live", kind: d.type, text: d.text });
    });
  } catch (e) {
    // Stopped or cut off: what the person already read stays, without the tool calls that did not finish.
    if (!summarize && written.trim()) await show(await saveMessage({ chatId: chat.id, role: "assistant", parts: [{ type: "text", text: written }] }));
    if (signal.aborted) return null;
    throw new Pause(aiErrorMessage(e, provider.name), "interrupted");
  }
  await recordUsage({ organizationId: chat.organizationId, userId: chat.userId, chatId: chat.id, provider: provider.name, model, usage: answer.usage });

  if (summarize) {
    const text = answer.parts.flatMap((p) => (p.type === "text" ? [p.text] : [])).join("\n\n");
    if (!text.trim()) throw new Pause("This chat is too long for the model. Start a new chat.");
    await show(await saveMessage({ chatId: chat.id, role: "summary", parts: [{ type: "text", text }], providerId: provider.id, model: model.id }));
    return "again";
  }

  const made = answer.parts.filter((p): p is AiToolCallPart => p.type === "tool_call");
  const message = await saveAnswer(chat, answer, made, { provider, model, auth, request });
  await show(message);
  await setState(chat.id, "running");
  if (answer.stop === "refusal") throw new Pause("The AI declined this request. Ask it in another way, or pick another model.");
  if (answer.stop === "context") throw new Pause("This chat is too long for the model. Start a new chat.");
  if (answer.stop === "length" && !made.length) throw new Pause("The answer reached the model's length limit.", "interrupted");
  if (!made.length && !answer.parts.some((p) => p.type === "text")) throw new Pause("The AI sent an empty answer.", "interrupted");
  return made.length ? "again" : null;
}

async function saveAnswer(chat: ChatRow, answer: Answer, made: AiToolCallPart[], o: { provider: ProviderRow; model: AiModel; auth: ApiAuth; request: Request }) {
  const rows = await Promise.all(
    made.map(async (part, position) => {
      const r = await resolve(part, o.auth);
      const preview = await previewOf(r, o.auth, o.request);
      const state = decide(r.kind, answer.stop === "tools", chat.mode);
      return {
        id: newId(),
        chatId: chat.id,
        position,
        callId: part.id,
        name: part.name,
        input: seal(part.input),
        preview: seal(preview),
        status: state.status,
        output: state.output ? encrypt(state.output) : null,
      };
    }),
  );
  return db.transaction(async (tx) => {
    const [message] = await tx
      .insert(schema.aiMessage)
      .values({ id: newId(), chatId: chat.id, role: "assistant", content: seal(answer.parts), raw: seal(answer.raw), providerId: o.provider.id, model: o.model.id })
      .returning();
    if (rows.length) await tx.insert(schema.aiToolCall).values(rows.map((r) => ({ ...r, messageId: message.id })));
    return message;
  });
}

/** What happens to a new tool call: look-ups run, changes wait, and in a read-only chat they are refused. */
export function decide(kind: "text" | "read" | "ask", complete: boolean, mode: AiMode): { status: CallRow["status"]; output?: string } {
  if (!complete) return { status: "failed", output: CUT_ANSWER };
  if (kind !== "ask") return { status: "allowed" };
  if (mode === "read") return { status: "failed", output: "This did not run: this chat is read only. The person can switch it to “Ask before changes” below the message box." };
  return { status: "pending" };
}
