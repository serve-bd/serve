import { and, asc, desc, eq, inArray, sql } from "drizzle-orm";
import type { AiCallView, AiChatView, AiChoice, AiMessageView, AiPart, AiPreview } from "@/lib/ai";
import { decrypt, decryptOrNull, encrypt } from "@/server/crypto";
import { db, schema } from "@/server/db";
import { newId } from "@/server/id";
import { isRunning } from "./hub";
import { seesPictures } from "./pictures";
import { readable } from "./readable";
import type { Connection } from "./providers/types";
import { chatUsage } from "./usage";

export type ChatRow = typeof schema.aiChat.$inferSelect;
export type MessageRow = typeof schema.aiMessage.$inferSelect;
export type CallRow = typeof schema.aiToolCall.$inferSelect;
export type ProviderRow = typeof schema.aiProvider.$inferSelect;

export const seal = (value: unknown) => encrypt(JSON.stringify(value));
export const unseal = <T>(stored: string) => JSON.parse(decrypt(stored)) as T;

export const connectionOf = (p: ProviderRow): Connection => ({ kind: p.kind, apiKey: decryptOrNull(p.apiKey), baseUrl: p.baseUrl, allowPrivate: p.allowPrivate });

/** The chat, only for the person who wrote it, in the organization it belongs to. */
export async function ownChat(chatId: string, organizationId: string, userId: string): Promise<ChatRow | null> {
  const [row] = await db
    .select()
    .from(schema.aiChat)
    .where(and(eq(schema.aiChat.id, chatId), eq(schema.aiChat.organizationId, organizationId), eq(schema.aiChat.userId, userId)));
  return row ?? null;
}

export const listChats = (organizationId: string, userId: string) =>
  db
    .select({ id: schema.aiChat.id, title: schema.aiChat.title, updatedAt: schema.aiChat.updatedAt })
    .from(schema.aiChat)
    .where(and(eq(schema.aiChat.organizationId, organizationId), eq(schema.aiChat.userId, userId)))
    .orderBy(desc(schema.aiChat.updatedAt))
    .limit(200);

export const messagesOf = (chatId: string) => db.select().from(schema.aiMessage).where(eq(schema.aiMessage.chatId, chatId)).orderBy(asc(schema.aiMessage.seq));
export const callsOf = (chatId: string) => db.select().from(schema.aiToolCall).where(eq(schema.aiToolCall.chatId, chatId)).orderBy(asc(schema.aiToolCall.position));

/** The page gets the start of a tool's answer: enough to check it. */
const SHOWN = 4000;

export function callView(c: CallRow): AiCallView {
  const preview = c.preview ? unseal<AiPreview>(c.preview) : null;
  const answer = decryptOrNull(c.output);
  const output = answer && readable(answer, c.status === "done" && !!preview?.request && !preview.request.startsWith("GET "));
  return {
    id: c.id,
    name: c.name,
    status: c.status,
    preview,
    output: output && output.length > SHOWN ? `${output.slice(0, SHOWN)}\n…` : output,
  };
}

export const messageView = (m: MessageRow, calls: CallRow[]): AiMessageView => ({
  id: m.id,
  role: m.role,
  parts: unseal<AiPart[]>(m.content).map((p) => (p.type === "tool_call" ? { ...p, input: {} } : p)),
  calls: calls.filter((c) => c.messageId === m.id).map(callView),
  createdAt: m.createdAt.toISOString(),
});

/** A chat saved as running that no run works on: Serve stopped in the middle. */
export const statusOf = (chat: Pick<ChatRow, "id" | "status">) => (chat.status === "running" && !isRunning(chat.id) ? "interrupted" : chat.status);

export async function chatView(chat: ChatRow): Promise<AiChatView> {
  const [messages, calls, usage] = await Promise.all([messagesOf(chat.id), callsOf(chat.id), chatUsage(chat.id)]);
  return {
    id: chat.id,
    title: chat.title,
    mode: chat.mode,
    providerId: chat.providerId,
    model: chat.model,
    status: statusOf(chat),
    error: chat.error,
    messages: messages.map((m) => messageView(m, calls)),
    ...usage,
  };
}

export async function saveMessage(m: { chatId: string; role: MessageRow["role"]; parts: AiPart[]; raw?: unknown; providerId?: string | null; model?: string | null }) {
  const [row] = await db
    .insert(schema.aiMessage)
    .values({
      id: newId(),
      chatId: m.chatId,
      role: m.role,
      content: seal(m.parts),
      raw: m.raw === undefined ? null : seal(m.raw),
      providerId: m.providerId ?? null,
      model: m.model ?? null,
    })
    .returning();
  return row;
}

export const providersOf = (organizationId: string) =>
  db.select().from(schema.aiProvider).where(eq(schema.aiProvider.organizationId, organizationId)).orderBy(asc(schema.aiProvider.createdAt));

export async function settingsOf(organizationId: string) {
  const [row] = await db.select().from(schema.aiSettings).where(eq(schema.aiSettings.organizationId, organizationId));
  return row ?? { organizationId, providerId: null, model: null, monthlyLimit: null, updatedAt: new Date() };
}

/** The models people can pick, and the one a new chat starts with. */
export async function choicesOf(organizationId: string): Promise<{ choices: AiChoice[]; first: { providerId: string; model: string } | null }> {
  const [providers, settings] = await Promise.all([providersOf(organizationId), settingsOf(organizationId)]);
  const choices = providers
    .filter((p) => p.enabled && p.models.length)
    .map((p) => ({ providerId: p.id, providerName: p.name, models: p.models.map((m) => ({ id: m.id, label: m.label, images: seesPictures(p.kind, m) })) }));
  const has = (providerId: string | null, model: string | null) => choices.some((c) => c.providerId === providerId && c.models.some((m) => m.id === model));
  const first = has(settings.providerId, settings.model)
    ? { providerId: settings.providerId!, model: settings.model! }
    : choices[0]
      ? { providerId: choices[0].providerId, model: choices[0].models[0].id }
      : null;
  return { choices, first };
}

/** Closes what a finished or replaced turn left open, so every tool call the AI made has an answer. */
export async function closeCalls(chatId: string, statuses: CallRow["status"][], status: CallRow["status"], output: string) {
  return db
    .update(schema.aiToolCall)
    .set({ status, output: encrypt(output), decidedAt: sql`coalesce(${schema.aiToolCall.decidedAt}, now())` })
    .where(and(eq(schema.aiToolCall.chatId, chatId), inArray(schema.aiToolCall.status, statuses)))
    .returning();
}
