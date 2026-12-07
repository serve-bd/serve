import { NextResponse, type NextRequest } from "next/server";
import { eq } from "drizzle-orm";
import { db, schema } from "@/server/db";
import { type DeliveryAnswer, onceDelivery, verifyWebhookSignature } from "@/server/git/signature";
import { applyPullRequest, applyPush, parsePullRequest, parsePush } from "@/server/git/events";
import { readBodyLimited } from "@/server/http-body";

export async function POST(request: NextRequest, ctx: RouteContext<"/api/webhooks/git/[serviceId]">) {
  const { serviceId } = await ctx.params;
  // Git providers send at most 25 MB.
  const raw = await readBodyLimited(request, 26 * 1024 * 1024);
  if (raw === null) return NextResponse.json({ error: "Payload too large" }, { status: 413 });
  const [service] = await db.select().from(schema.service).where(eq(schema.service.id, serviceId));
  if (!service) return NextResponse.json({ error: "Unknown service" }, { status: 404 });

  const valid = verifyWebhookSignature(request.headers, raw, service.webhookSecret, request.nextUrl.searchParams.get("secret"));
  if (!valid) return NextResponse.json({ error: "Invalid signature" }, { status: 401 });
  const { status, body } = await onceDelivery(`service:${service.id}`, raw, () => handleDelivery(request.headers, raw, service));
  return NextResponse.json(body, { status });
}

/** What one delivery does to the service, as the answer the git provider shows for it. */
async function handleDelivery(headers: Headers, raw: string, service: typeof schema.service.$inferSelect): Promise<DeliveryAnswer> {
  let body: Record<string, unknown>;
  try {
    body = raw ? JSON.parse(raw) : {};
  } catch {
    return { status: 400, body: { error: "Expected a JSON payload" } };
  }
  const prEvent = parsePullRequest(headers, body);
  if (prEvent) return { status: 200, body: { ok: true, ...(await applyPullRequest(service, prEvent)) } };

  const push = parsePush(headers, body);
  if (push === "ping") return { status: 200, body: { ok: true, message: "pong" } };
  if (!push) return { status: 200, body: { ok: true, skipped: "Not a push event" } };
  return { status: 200, body: { ok: true, ...(await applyPush(service, push)) } };
}
