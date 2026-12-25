"use server";

import { and, desc, eq, gte, sql } from "drizzle-orm";
import { z } from "zod";
import { AI_KINDS, type AiKind, type AiModel, ownAddress } from "@/lib/ai";
import { act, UserError } from "@/server/action";
import { logActivity } from "@/server/activity";
import { connectionOf, listChats, ownChat, type ProviderRow, providersOf } from "@/server/agent/chats";
import { emit, stopRun } from "@/server/agent/hub";
import { startModels } from "@/server/agent/prices";
import { aiErrorMessage, providerFor } from "@/server/agent/providers";
import type { Connection } from "@/server/agent/providers/types";
import { monthStart } from "@/server/agent/usage";
import { requireOrgAdmin, requirePermission } from "@/server/auth";
import { decryptOrNull, encrypt } from "@/server/crypto";
import { db, schema } from "@/server/db";
import { newId } from "@/server/id";
import { hostIsPrivate } from "@/server/net/public-host";

const kinds = AI_KINDS.map((k) => k.value) as [AiKind, ...AiKind[]];
const fields = z.object({
  kind: z.enum(kinds),
  name: z.string().trim().min(1, "Enter a name.").max(60),
  baseUrl: z.string().trim().max(500),
  /** Empty keeps the stored key when editing. */
  apiKey: z.string().trim().max(1000),
});

async function admin() {
  const ctx = await requireOrgAdmin();
  // Keys and the bill are the whole organization's.
  if (ctx.projectIds) throw new UserError("Only admins with access to every project manage AI connections.");
  return ctx;
}

async function ownProvider(id: string, organizationId: string): Promise<ProviderRow> {
  const [row] = await db
    .select()
    .from(schema.aiProvider)
    .where(and(eq(schema.aiProvider.id, id), eq(schema.aiProvider.organizationId, organizationId)));
  if (!row) throw new UserError("This connection no longer exists.");
  return row;
}

/** Checks the address, then asks for the model list: that proves the key and costs nothing. */
async function check(f: z.output<typeof fields>, isInstanceAdmin: boolean, stored?: ProviderRow) {
  let baseUrl: string | null = null;
  let allowPrivate = false;
  if (ownAddress(f.kind)) {
    const url = URL.canParse(f.baseUrl) ? new URL(f.baseUrl) : null;
    if (!url || !/^https?:$/.test(url.protocol) || url.username || url.password)
      throw new UserError(f.kind === "ollama" ? "Enter an address like http://192.168.1.20:11434." : "Enter an address like https://openrouter.ai/api/v1.");
    baseUrl = f.baseUrl.replace(/\/+$/, "");
    // Ollama's own address, as people know it: its OpenAI API is below it.
    if (f.kind === "ollama" && !baseUrl.endsWith("/v1")) baseUrl += "/v1";
    allowPrivate = await hostIsPrivate(baseUrl);
    if (allowPrivate && !isInstanceAdmin) throw new UserError("This address does not resolve, or is inside the private network. Only Root admins may add one there.");
  }
  // A stored key only goes to the address it was saved for: another one could be anybody's.
  if (stored && !f.apiKey && stored.apiKey && stored.baseUrl !== baseUrl) throw new UserError("The address changed: enter the key again.");
  const apiKey = f.apiKey || (stored ? decryptOrNull(stored.apiKey) : null);
  if (!apiKey && !ownAddress(f.kind)) throw new UserError("Enter the API key.");
  const connection: Connection = { kind: f.kind, apiKey, baseUrl, allowPrivate };
  const listed = await modelsOf(connection, f.name);
  return { connection, listed };
}

async function modelsOf(c: Connection, name: string): Promise<AiModel[]> {
  let listed: AiModel[];
  try {
    listed = await providerFor(c).models();
  } catch (e) {
    throw new UserError(aiErrorMessage(e, name));
  }
  if (!listed.length) throw new UserError(`${name} lists no models for this key.`);
  return listed.slice(0, 2000);
}

export async function addAiProvider(input: z.input<typeof fields>) {
  return act(async () => {
    const ctx = await admin();
    const f = fields.parse(input);
    const { connection, listed } = await check(f, ctx.isInstanceAdmin);
    const id = newId();
    await db.insert(schema.aiProvider).values({
      id,
      organizationId: ctx.org.id,
      kind: f.kind,
      name: f.name,
      baseUrl: connection.baseUrl,
      allowPrivate: connection.allowPrivate,
      apiKey: connection.apiKey ? encrypt(connection.apiKey) : null,
      models: startModels(f.kind, listed),
    });
    await logActivity({ userId: ctx.user.id, organizationId: ctx.org.id, action: "ai.provider.create", message: `Connected ${f.name} for the AI agent` });
    return { id };
  });
}

export async function updateAiProvider(id: string, input: z.input<typeof fields>) {
  return act(async () => {
    const ctx = await admin();
    const stored = await ownProvider(id, ctx.org.id);
    const f = { ...fields.parse(input), kind: stored.kind };
    const { connection } = await check(f, ctx.isInstanceAdmin, stored);
    await db
      .update(schema.aiProvider)
      .set({
        name: f.name,
        baseUrl: connection.baseUrl,
        allowPrivate: connection.allowPrivate,
        apiKey: connection.apiKey ? encrypt(connection.apiKey) : null,
        updatedAt: new Date(),
      })
      .where(eq(schema.aiProvider.id, id));
    await logActivity({ userId: ctx.user.id, organizationId: ctx.org.id, action: "ai.provider.update", message: `Changed the AI connection ${f.name}` });
    return null;
  });
}

export async function setAiProviderEnabled(id: string, enabled: boolean) {
  return act(async () => {
    const ctx = await admin();
    const p = await ownProvider(id, ctx.org.id);
    await db
      .update(schema.aiProvider)
      .set({ enabled: z.boolean().parse(enabled), updatedAt: new Date() })
      .where(eq(schema.aiProvider.id, p.id));
    await logActivity({ userId: ctx.user.id, organizationId: ctx.org.id, action: "ai.provider.update", message: `${enabled ? "Resumed" : "Paused"} the AI connection ${p.name}` });
    return null;
  });
}

export async function deleteAiProvider(id: string) {
  return act(async () => {
    const ctx = await admin();
    const p = await ownProvider(id, ctx.org.id);
    await db.delete(schema.aiProvider).where(eq(schema.aiProvider.id, p.id));
    await logActivity({ userId: ctx.user.id, organizationId: ctx.org.id, action: "ai.provider.delete", message: `Removed the AI connection ${p.name}` });
    return null;
  });
}

/** Every model the key can use, for the picker. */
export async function availableAiModels(id: string) {
  return act(async () => {
    const ctx = await admin();
    const p = await ownProvider(id, ctx.org.id);
    return modelsOf(connectionOf(p), p.name);
  });
}

const amount = z.number().min(0).max(100_000);
const rates = { input: amount, cached: amount, cacheWrite: amount, output: amount };
const models = z
  .array(
    z.object({
      id: z.string().trim().min(1).max(200),
      label: z.string().trim().min(1).max(200),
      context: z.number().int().min(1000).max(100_000_000),
      maxOutput: z.number().int().min(1).max(100_000_000).optional(),
      price: z.object({ ...rates, long: z.object({ ...rates, over: z.number().int().min(1) }).optional() }).nullable(),
      adaptive: z.boolean().optional(),
      effort: z.boolean().optional(),
      images: z.boolean().optional(),
    }),
  )
  .min(1, "Pick at least one model.")
  .max(200);

export async function setAiModels(id: string, input: z.input<typeof models>) {
  return act(async () => {
    const ctx = await admin();
    const p = await ownProvider(id, ctx.org.id);
    await db
      .update(schema.aiProvider)
      .set({ models: models.parse(input), updatedAt: new Date() })
      .where(eq(schema.aiProvider.id, p.id));
    return null;
  });
}

const settings = z.object({ providerId: z.string().max(64).nullable(), model: z.string().max(200).nullable(), monthlyLimit: z.number().min(0).max(1_000_000).nullable() });

export async function saveAiSettings(input: z.input<typeof settings>) {
  return act(async () => {
    const ctx = await admin();
    const s = settings.parse(input);
    if (s.providerId) await ownProvider(s.providerId, ctx.org.id);
    const [was] = await db.select().from(schema.aiSettings).where(eq(schema.aiSettings.organizationId, ctx.org.id));
    await db
      .insert(schema.aiSettings)
      .values({ organizationId: ctx.org.id, ...s })
      .onConflictDoUpdate({ target: schema.aiSettings.organizationId, set: { ...s, updatedAt: new Date() } });
    if ((was?.monthlyLimit ?? null) !== s.monthlyLimit)
      await logActivity({
        userId: ctx.user.id,
        organizationId: ctx.org.id,
        action: "ai.limit",
        message: s.monthlyLimit === null ? "Removed the monthly limit of the AI agent" : `Set the monthly limit of the AI agent to $${s.monthlyLimit}`,
      });
    return null;
  });
}

/** What the AI page shows. Keys never leave the server. */
export async function aiSettingsProps() {
  const ctx = await admin();
  const u = schema.aiUsage;
  const [providers, [saved], people] = await Promise.all([
    providersOf(ctx.org.id),
    db.select().from(schema.aiSettings).where(eq(schema.aiSettings.organizationId, ctx.org.id)),
    db
      .select({
        userId: u.userId,
        name: schema.user.name,
        tokens: sql<number>`sum(${u.inputTokens}::bigint + ${u.cachedTokens} + ${u.cacheWriteTokens} + ${u.outputTokens})`.mapWith(Number),
        cost: sql<number>`coalesce(sum(${u.cost}), 0)`.mapWith(Number),
        unpriced: sql<number>`count(*) filter (where ${u.cost} is null)`.mapWith(Number),
      })
      .from(u)
      .leftJoin(schema.user, eq(u.userId, schema.user.id))
      .where(and(eq(u.organizationId, ctx.org.id), gte(u.createdAt, monthStart())))
      .groupBy(u.userId, schema.user.name)
      .orderBy(desc(sql`coalesce(sum(${u.cost}), 0)`)),
  ]);
  return {
    providers: providers.map(({ apiKey, organizationId: _o, ...p }) => ({ ...p, hasKey: !!apiKey })),
    settings: { providerId: saved?.providerId ?? null, model: saved?.model ?? null, monthlyLimit: saved?.monthlyLimit ?? null },
    people,
    isInstanceAdmin: ctx.isInstanceAdmin,
  };
}

export async function myAiChats() {
  return act(async () => {
    const ctx = await requirePermission("agent.use");
    return listChats(ctx.org.id, ctx.user.id);
  });
}

async function mine(chatId: string) {
  const ctx = await requirePermission("agent.use");
  const chat = await ownChat(chatId, ctx.org.id, ctx.user.id);
  if (!chat) throw new UserError("This chat no longer exists.");
  return chat;
}

export async function renameAiChat(chatId: string, title: string) {
  return act(async () => {
    const chat = await mine(chatId);
    const name = z.string().trim().min(1, "Enter a name.").max(100).parse(title);
    await db.update(schema.aiChat).set({ title: name }).where(eq(schema.aiChat.id, chat.id));
    emit(chat.id, { type: "title", title: name });
    return null;
  });
}

export async function deleteAiChat(chatId: string) {
  return act(async () => {
    const chat = await mine(chatId);
    stopRun(chat.id);
    await db.delete(schema.aiChat).where(eq(schema.aiChat.id, chat.id));
    return null;
  });
}
