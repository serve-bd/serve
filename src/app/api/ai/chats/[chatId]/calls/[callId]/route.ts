import { and, eq } from "drizzle-orm";
import { after, type NextRequest } from "next/server";
import { z } from "zod";
import type { AiPreview } from "@/lib/ai";
import { UserError } from "@/server/action";
import { callsOf, messagesOf, messageView, unseal } from "@/server/agent/chats";
import { emit } from "@/server/agent/hub";
import { ready, startRun } from "@/server/agent/loop";
import { agentRoute, chatOf, readInput } from "@/server/agent/request";
import { encrypt } from "@/server/crypto";
import { db, schema } from "@/server/db";
import { requireDeleteProof } from "@/server/delete-proof";

/**
 * Allow, or do not allow, one saved call. The browser sends the decision only: what runs is what
 * Serve saved and showed on the card.
 */
export function POST(request: NextRequest, { params }: { params: Promise<{ chatId: string; callId: string }> }) {
  return agentRoute(async (ctx) => {
    const { allow, password } = await readInput(request, z.object({ allow: z.boolean(), password: z.string().max(200).nullish() }));
    const { chatId, callId } = await params;
    const chat = await chatOf(chatId, ctx);
    const mine = and(eq(schema.aiToolCall.id, callId), eq(schema.aiToolCall.chatId, chat.id), eq(schema.aiToolCall.status, "pending"));
    const [call] = await db.select().from(schema.aiToolCall).where(mine);
    if (!call) throw new UserError("This was decided already.");
    const needsProof = !!call.preview && unseal<AiPreview>(call.preview).password;
    if (allow && needsProof) await requireDeleteProof(ctx, password);
    // Of two clicks, only the one that finds the call still waiting counts.
    const [decided] = await db
      .update(schema.aiToolCall)
      .set({
        status: allow ? "allowed" : "denied",
        confirmed: allow && needsProof,
        decidedAt: new Date(),
        ...(allow ? {} : { output: encrypt("The person did not allow this.") }),
      })
      .where(mine)
      .returning();
    if (!decided) throw new UserError("This was decided already.");
    const [messages, calls] = await Promise.all([messagesOf(chat.id), callsOf(chat.id)]);
    const message = messages.find((m) => m.id === decided.messageId);
    if (message) emit(chat.id, { type: "message", message: messageView(message, calls) });
    if (await ready(chat.id)) {
      const run = startRun(chat.id, request);
      if (run) after(() => run);
    }
    return Response.json({ ok: true });
  });
}
