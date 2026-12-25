import type { NextRequest } from "next/server";
import { chatView } from "@/server/agent/chats";
import { type AgentEvent, listen, liveText } from "@/server/agent/hub";
import { agentRoute, chatOf } from "@/server/agent/request";

export const dynamic = "force-dynamic";

/** The chat as it is, then everything that happens in it. A page that reconnects starts from the whole chat again. */
export function GET(request: NextRequest, { params }: { params: Promise<{ chatId: string }> }) {
  return agentRoute(async (ctx) => {
    const chat = await chatOf((await params).chatId, ctx);
    const encoder = new TextEncoder();
    let stop = () => {};
    const body = new ReadableStream<Uint8Array>({
      async start(controller) {
        const write = (chunk: string) => {
          try {
            controller.enqueue(encoder.encode(chunk));
          } catch {
            stop();
          }
        };
        const send = (e: unknown) => write(`data: ${JSON.stringify(e)}\n\n`);
        // Events during the first read wait for it, so none is lost and none comes before the chat.
        let waiting: AgentEvent[] | null = [];
        const unlisten = listen(chat.id, (e) => (waiting ? waiting.push(e) : send(e)));
        const ping = setInterval(() => write(": ping\n\n"), 25_000);
        stop = () => {
          clearInterval(ping);
          unlisten();
          try {
            controller.close();
          } catch {}
        };
        request.signal.addEventListener("abort", () => stop());
        write("retry: 2000\n\n");
        const view = await chatView(await chatOf(chat.id, ctx)).catch(() => null);
        if (!view) return stop();
        // The live text now holds what was written while the chat was read.
        const live = liveText(chat.id).map((l) => ({ ...l }));
        const missed = waiting.filter((e) => e.type !== "live");
        waiting = null;
        send({ type: "chat", chat: view });
        for (const e of missed) send(e);
        for (const l of live) send({ type: "live", ...l });
      },
      cancel() {
        stop();
      },
    });
    return new Response(body, {
      headers: { "content-type": "text/event-stream; charset=utf-8", "cache-control": "no-cache, no-transform", connection: "keep-alive", "x-accel-buffering": "no" },
    });
  });
}
