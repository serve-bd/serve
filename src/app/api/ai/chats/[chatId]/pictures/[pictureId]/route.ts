import type { NextRequest } from "next/server";
import { pictureOf } from "@/server/agent/pictures";
import { agentRoute, chatOf } from "@/server/agent/request";

/** A picture of a chat, only for the person who added it. */
export function GET(_request: NextRequest, { params }: { params: Promise<{ chatId: string; pictureId: string }> }) {
  return agentRoute(async (ctx) => {
    const { chatId, pictureId } = await params;
    const chat = await chatOf(chatId, ctx);
    const bytes = await pictureOf(chat.id, pictureId);
    if (!bytes) return Response.json({ error: "Picture not found." }, { status: 404 });
    return new Response(new Uint8Array(bytes), {
      headers: { "content-type": "image/jpeg", "x-content-type-options": "nosniff", "cache-control": "private, no-store" },
    });
  });
}
