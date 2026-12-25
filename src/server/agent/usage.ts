import { and, eq, gte, sql } from "drizzle-orm";
import { aiCost, type AiModel, type AiTokens } from "@/lib/ai";
import { db, schema } from "@/server/db";
import { newId } from "@/server/id";

export const monthStart = (now = new Date()) => new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), 1));

export async function spentThisMonth(organizationId: string) {
  const [row] = await db
    .select({ cost: sql<number>`coalesce(sum(${schema.aiUsage.cost}), 0)`.mapWith(Number) })
    .from(schema.aiUsage)
    .where(and(eq(schema.aiUsage.organizationId, organizationId), gte(schema.aiUsage.createdAt, monthStart())));
  return row?.cost ?? 0;
}

/** Why the organization's limit stops the next request; null when it may go. */
export function limitReason(limit: number | null, spent: number, model: AiModel): string | null {
  if (limit === null) return null;
  if (!model.price) return `${model.label} has no price, so Serve cannot hold it to your organization's monthly limit. Pick another model, or ask an admin to enter its price.`;
  // ponytail: checked before each request, so the last one can go a little over.
  if (spent >= limit) return `Your organization reached its limit of $${limit.toFixed(2)} for this month. An admin can raise it in Integrations → AI providers.`;
  return null;
}

export async function recordUsage(o: { organizationId: string; userId: string; chatId: string; provider: string; model: AiModel; usage: AiTokens }) {
  await db.insert(schema.aiUsage).values({
    id: newId(),
    organizationId: o.organizationId,
    userId: o.userId,
    chatId: o.chatId,
    provider: o.provider,
    model: o.model.id,
    inputTokens: o.usage.input,
    cachedTokens: o.usage.cached,
    cacheWriteTokens: o.usage.cacheWrite,
    outputTokens: o.usage.output,
    cost: aiCost(o.model.price, o.usage),
  });
}

/** Tokens and dollars of one chat. The cost is null when no request of it had a price. */
export async function chatUsage(chatId: string) {
  const u = schema.aiUsage;
  const [row] = await db
    .select({
      tokens: sql<number>`coalesce(sum(${u.inputTokens}::bigint + ${u.cachedTokens} + ${u.cacheWriteTokens} + ${u.outputTokens}), 0)`.mapWith(Number),
      cost: sql<number | null>`sum(${u.cost})`,
    })
    .from(u)
    .where(eq(u.chatId, chatId));
  return { tokens: row?.tokens ?? 0, cost: row?.cost === null || row?.cost === undefined ? null : Number(row.cost) };
}
