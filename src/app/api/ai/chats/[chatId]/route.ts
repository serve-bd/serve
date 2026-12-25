import { after, type NextRequest } from "next/server";
import { z } from "zod";
import { UserError } from "@/server/action";
import { messagesOf, statusOf } from "@/server/agent/chats";
import { isRunning, stopRun } from "@/server/agent/hub";
import { startRun } from "@/server/agent/loop";
import { agentRoute, chatOf, readInput } from "@/server/agent/request";

/** Stop the run, go on after an interruption or an error, or replace the chat so far by a summary. */
export function POST(request: NextRequest, { params }: { params: Promise<{ chatId: string }> }) {
  return agentRoute(async (ctx) => {
    const { action } = await readInput(request, z.object({ action: z.enum(["stop", "continue", "compact"]) }));
    const chat = await chatOf((await params).chatId, ctx);
    if (action === "stop") stopRun(chat.id);
    else if (action === "compact") {
      if (isRunning(chat.id)) throw new UserError("The agent is still working. Stop it first, or wait.");
      if (chat.status === "waiting") throw new UserError("A change waits for you. Allow it or not first.");
      if ((await messagesOf(chat.id)).at(-1)?.role === "summary") throw new UserError("This chat is already summarized.");
      const run = startRun(chat.id, request, true);
      if (run) after(() => run);
    } else {
      if (!["interrupted", "failed"].includes(statusOf(chat))) throw new UserError("There is nothing to continue.");
      const run = startRun(chat.id, request);
      if (run) after(() => run);
    }
    return Response.json({ ok: true });
  });
}
