import { eq } from "drizzle-orm";
import { after, type NextRequest } from "next/server";
import { z } from "zod";
import type { AiPart } from "@/lib/ai";
import { UserError } from "@/server/action";
import { callsOf, type ChatRow, closeCalls, choicesOf, messagesOf, messageView, saveMessage } from "@/server/agent/chats";
import { emit, isRunning } from "@/server/agent/hub";
import { startRun } from "@/server/agent/loop";
import { agentTools, contextLine, SYSTEM } from "@/server/agent/prompt";
import { readPicture, savePictures } from "@/server/agent/pictures";
import { agentRoute, chatOf, MAX_PICTURES_BODY, readInput } from "@/server/agent/request";
import { firstTitle, nameChat } from "@/server/agent/title";
import { db, schema } from "@/server/db";
import { newId } from "@/server/id";

const input = z
  .object({
    chatId: z.string().max(64).nullish(),
    text: z.string().trim().max(200_000, "This message is too long."),
    providerId: z.string().max(64),
    model: z.string().max(200),
    mode: z.enum(["ask", "read"]),
    /** The dashboard page the person came from, so "this service" means something. */
    page: z
      .string()
      .regex(/^\/[\w\-./]{0,300}$/)
      .nullish()
      .catch(null),
    /** The service picked from a command's list, so names that exist twice are no question. The tools check access as always. */
    service: z
      .string()
      .regex(/^[\w-]{1,64}$/)
      .nullish(),
    /** JPEGs in base64. */
    pictures: z.array(z.string()).default([]),
  })
  .refine((m) => m.text || m.pictures.length, "Write a message.");

/** Sends a message: starts a chat, or goes on with one. The answer arrives through the chat's events. */
export function POST(request: NextRequest) {
  return agentRoute(async (ctx) => {
    const m = await readInput(request, input, MAX_PICTURES_BODY);
    const { choices } = await choicesOf(ctx.org.id);
    const model = choices.find((c) => c.providerId === m.providerId)?.models.find((x) => x.id === m.model);
    if (!model) throw new UserError("This model is not available. Pick another one.");
    if (m.pictures.length && !model.images) throw new UserError(`${model.label} cannot see pictures. Pick another model.`);
    const pictures = m.pictures.map(readPicture);
    const picked = { providerId: m.providerId, model: m.model, mode: m.mode };

    let chat: ChatRow;
    if (m.chatId) {
      chat = await chatOf(m.chatId, ctx);
      if (isRunning(chat.id)) throw new UserError("The agent is still working. Stop it first, or wait.");
      await db
        .update(schema.aiChat)
        .set({ ...picked, updatedAt: new Date() })
        .where(eq(schema.aiChat.id, chat.id));
      // A new message instead of a decision: nothing that waited may run later.
      const closed = await closeCalls(chat.id, ["pending", "allowed"], "denied", "The person did not allow this. They wrote a new message instead.");
      if (closed.length) {
        const [messages, calls] = await Promise.all([messagesOf(chat.id), callsOf(chat.id)]);
        for (const x of messages) if (closed.some((c) => c.messageId === x.id)) emit(chat.id, { type: "message", message: messageView(x, calls) });
      }
    } else {
      const title = firstTitle(m.text);
      [chat] = await db
        .insert(schema.aiChat)
        .values({ id: newId(), organizationId: ctx.org.id, userId: ctx.user.id, title, system: SYSTEM, tools: agentTools(), ...picked })
        .returning();
    }
    const raw = `${contextLine({ now: new Date(), role: ctx.roleName, mode: m.mode, page: m.page ?? null, service: m.service ?? null })}\n\n${m.text}`;
    const parts: AiPart[] = [...(await savePictures(chat.id, pictures)), ...(m.text ? [{ type: "text" as const, text: m.text }] : [])];
    const saved = await saveMessage({ chatId: chat.id, role: "user", parts, raw });
    emit(chat.id, { type: "message", message: messageView(saved, []) });
    const run = startRun(chat.id, request);
    const named = nameChat(chat.id, ctx.org.id, ctx.user.id);
    after(() => Promise.all([run, named]));
    return Response.json({ chatId: chat.id });
  });
}
