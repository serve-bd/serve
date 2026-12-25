import http from "node:http";
import type { AddressInfo } from "node:net";

/** One answer of the fake AI. */
export type FakeStep = {
  text?: string;
  note?: string;
  calls?: { name: string; input: unknown }[];
  /** Broken JSON instead of the calls' input. */
  broken?: boolean;
  stop?: "length" | "refusal";
  /** An HTTP error instead of an answer. */
  status?: number;
  message?: string;
  /** Ends the connection in the middle of the answer. */
  cut?: boolean;
  /** Milliseconds between pieces of the text. */
  slow?: number;
};
type Body = Record<string, unknown> & { model: string };
export type FakeRequest = { url: string; headers: http.IncomingHttpHeaders; body: Body };

/**
 * A server that speaks the APIs of Anthropic (/v1/messages), OpenAI (/v1/responses) and the
 * OpenAI-compatible ones (/v1/chat/completions), so tests run the real libraries and never a
 * real, paid AI. `next` says what it answers.
 */
export async function fakeAi(next: (r: FakeRequest) => FakeStep, port = 0) {
  const requests: FakeRequest[] = [];
  let n = 0;
  const server = http.createServer(async (req, res) => {
    const chunks: Buffer[] = [];
    for await (const c of req) chunks.push(c as Buffer);
    const url = req.url ?? "";
    if (url.includes("/models")) {
      const data = [
        {
          id: "claude-opus-5-6",
          display_name: "Claude Opus 5.6",
          max_input_tokens: 1_000_000,
          max_tokens: 128_000,
          capabilities: { thinking: { types: { adaptive: { supported: true } } }, effort: { supported: true } },
        },
        { id: "gpt-6.2-sol" },
        { id: "deepseek-v4-pro" },
        { id: "fake/model", name: "Fake", context_length: 64_000, pricing: { prompt: "0.000001", completion: "0.000002" } },
      ];
      if (/wrong/.test(String(req.headers.authorization ?? req.headers["x-api-key"]))) {
        res.writeHead(401, { "content-type": "application/json" });
        return res.end(JSON.stringify({ error: { type: "authentication_error", message: "invalid x-api-key" } }));
      }
      res.writeHead(200, { "content-type": "application/json" });
      return res.end(JSON.stringify({ object: "list", data, has_more: false }));
    }
    if (url === "/api/show") {
      res.writeHead(200, { "content-type": "application/json" });
      return res.end(JSON.stringify({ capabilities: ["completion", "tools", "vision"] }));
    }
    const request = { url, headers: req.headers, body: JSON.parse(Buffer.concat(chunks).toString() || "{}") as Body };
    requests.push(request);
    const step = next(request);
    if (step.status) {
      res.writeHead(step.status, { "content-type": "application/json", "x-should-retry": "false" });
      return res.end(JSON.stringify({ type: "error", error: { type: "error", message: step.message ?? "no" } }));
    }
    res.writeHead(200, { "content-type": "text/event-stream" });
    const send = (data: unknown, event?: string) => res.write(`${event ? `event: ${event}\n` : ""}data: ${typeof data === "string" ? data : JSON.stringify(data)}\n\n`);
    const pieces = (step.text ?? "").match(/[\s\S]{1,12}/g) ?? [];
    const wait = () => new Promise((r) => setTimeout(r, step.slow ?? 0));
    const calls = (step.calls ?? []).map((c) => ({ ...c, id: `call_${++n}`, json: step.broken ? '{"serviceId": "a' : JSON.stringify(c.input) }));
    const end = () => (step.cut ? res.destroy() : res.end());

    if (url.endsWith("/messages") || url.includes("/messages?")) {
      const usage = { input_tokens: 100, cache_read_input_tokens: 50, cache_creation_input_tokens: 10, output_tokens: 1 };
      send(
        { type: "message_start", message: { id: `msg_${++n}`, type: "message", role: "assistant", model: request.body.model, content: [], stop_reason: null, usage } },
        "message_start",
      );
      let i = 0;
      const block = (start: unknown, deltas: unknown[]) => {
        send({ type: "content_block_start", index: i, content_block: start }, "content_block_start");
        for (const delta of deltas) send({ type: "content_block_delta", index: i, delta }, "content_block_delta");
        send({ type: "content_block_stop", index: i++ }, "content_block_stop");
      };
      block({ type: "thinking", thinking: "", signature: "" }, [
        ...(step.note ? [{ type: "thinking_delta", thinking: step.note }] : []),
        { type: "signature_delta", signature: `sig${n}` },
      ]);
      if (pieces.length) {
        send({ type: "content_block_start", index: i, content_block: { type: "text", text: "" } }, "content_block_start");
        for (const text of pieces) {
          send({ type: "content_block_delta", index: i, delta: { type: "text_delta", text } }, "content_block_delta");
          await wait();
        }
        send({ type: "content_block_stop", index: i++ }, "content_block_stop");
      }
      if (step.cut) return end();
      for (const c of calls) block({ type: "tool_use", id: c.id, name: c.name, input: {} }, [{ type: "input_json_delta", partial_json: c.json }]);
      const stop_reason = step.stop === "length" ? "max_tokens" : step.stop === "refusal" ? "refusal" : calls.length ? "tool_use" : "end_turn";
      send({ type: "message_delta", delta: { stop_reason, stop_sequence: null }, usage: { output_tokens: 20 } }, "message_delta");
      send({ type: "message_stop" }, "message_stop");
      return end();
    }

    if (url.endsWith("/responses")) {
      const reasoning = { type: "reasoning", id: `rs_${++n}`, summary: [], encrypted_content: "enc" };
      send({ type: "response.output_item.done", output_index: 0, item: reasoning });
      for (const delta of pieces) {
        send({ type: "response.output_text.delta", item_id: "m", output_index: 1, content_index: 0, delta });
        await wait();
      }
      if (step.cut) return end();
      if (pieces.length)
        send({
          type: "response.output_item.done",
          output_index: 1,
          item: { type: "message", id: `m_${n}`, role: "assistant", status: "completed", content: [{ type: "output_text", text: step.text, annotations: [] }] },
        });
      for (const c of calls)
        send({ type: "response.output_item.done", item: { type: "function_call", id: `fc_${c.id}`, call_id: c.id, name: c.name, arguments: c.json, status: "completed" } });
      const incomplete = step.stop ? { reason: step.stop === "length" ? "max_output_tokens" : "content_filter" } : null;
      send({
        type: incomplete ? "response.incomplete" : "response.completed",
        response: {
          status: incomplete ? "incomplete" : "completed",
          incomplete_details: incomplete,
          usage: {
            input_tokens: 160,
            input_tokens_details: { cached_tokens: 50, cache_write_tokens: 10 },
            output_tokens: 20,
            output_tokens_details: { reasoning_tokens: 0 },
            total_tokens: 180,
          },
        },
      });
      return end();
    }

    const chunk = (delta: unknown, finish_reason: string | null = null) => send({ id: "c", object: "chat.completion.chunk", choices: [{ index: 0, delta, finish_reason }] });
    chunk({ role: "assistant", reasoning_content: "thinking" });
    for (const content of pieces) {
      chunk({ content });
      await wait();
    }
    if (step.cut) return end();
    calls.forEach((c, index) => {
      chunk({ tool_calls: [{ index, id: c.id, type: "function", function: { name: c.name, arguments: "" } }] });
      for (const part of c.json.match(/[\s\S]{1,9}/g) ?? []) chunk({ tool_calls: [{ index, function: { arguments: part } }] });
    });
    chunk({}, step.stop === "length" ? "length" : step.stop === "refusal" ? "content_filter" : calls.length ? "tool_calls" : "stop");
    send({
      id: "c",
      object: "chat.completion.chunk",
      choices: [],
      usage: { prompt_tokens: 160, completion_tokens: 20, total_tokens: 180, prompt_tokens_details: { cached_tokens: 50 } },
    });
    send("[DONE]");
    end();
  });
  await new Promise<void>((r) => server.listen(port, "127.0.0.1", r));
  return { url: `http://127.0.0.1:${(server.address() as AddressInfo).port}`, requests, close: () => new Promise((r) => (server.closeAllConnections(), server.close(r))) };
}
