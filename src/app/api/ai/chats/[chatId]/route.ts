import { after, type NextRequest } from "next/server";
import { z } from "zod";
import { UserError } from "@/server/action";
import { statusOf } from "@/server/agent/chats";
import { stopRun } from "@/server/agent/hub";
import { startRun } from "@/server/agent/loop";
import { agentRoute, chatOf, readInput } from "@/server/agent/request";

/** Stop the run, or go on after an interruption or an error. */
export function POST(request: NextRequest, { params }: { params: Promise<{ chatId: string }> }) {
  return agentRoute(async (ctx) => {
    const { action } = await readInput(request, z.object({ action: z.enum(["stop", "continue"]) }));
    const chat = await chatOf((await params).chatId, ctx);
    if (action === "stop") stopRun(chat.id);
    else {
      if (!["interrupted", "failed"].includes(statusOf(chat))) throw new UserError("There is nothing to continue.");
      const run = startRun(chat.id, request);
      if (run) after(() => run);
    }
    return Response.json({ ok: true });
  });
}
