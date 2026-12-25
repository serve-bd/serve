import type { z } from "zod";
import { UserError } from "@/server/action";
import { ForbiddenError, type OrgContext, requirePermission } from "@/server/auth";
import { readBodyLimited } from "@/server/http-body";
import { type ChatRow, ownChat } from "./chats";

const MAX_BODY = 1_000_000;
/** With pictures. Next.js cuts a request off at 10 MB. */
export const MAX_PICTURES_BODY = 9_000_000;

/** A route of the agent's page: the signed-in member, their input, and errors as {error}. */
export async function agentRoute(run: (ctx: OrgContext) => Promise<Response>): Promise<Response> {
  try {
    return await run(await requirePermission("agent.use"));
  } catch (e) {
    if (e instanceof ForbiddenError) return Response.json({ error: e.message }, { status: 403 });
    if (e instanceof UserError) return Response.json({ error: e.message }, { status: 400 });
    if (e && typeof e === "object" && String((e as { digest?: unknown }).digest).startsWith("NEXT_REDIRECT")) return Response.json({ error: "Sign in again." }, { status: 401 });
    console.error("[agent]", e);
    return Response.json({ error: "Something went wrong. Check the server logs." }, { status: 500 });
  }
}

export async function readInput<T extends z.ZodType>(request: Request, schema: T, max = MAX_BODY): Promise<z.output<T>> {
  const text = await readBodyLimited(request, max);
  if (text === null) throw new UserError("This message is too big.");
  let json: unknown = null;
  try {
    json = JSON.parse(text);
  } catch {
    // Refused below.
  }
  const parsed = schema.safeParse(json);
  if (!parsed.success) throw new UserError(parsed.error.issues[0]?.message ?? "Invalid input.");
  return parsed.data;
}

export async function chatOf(chatId: string, ctx: OrgContext): Promise<ChatRow> {
  const chat = await ownChat(chatId, ctx.org.id, ctx.user.id);
  if (!chat) throw new UserError("Chat not found.");
  return chat;
}
