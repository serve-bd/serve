import OpenAI from "openai";
import type { AiPart } from "@/lib/ai";
import { describe } from "../prices";
import { type AskInput, type Connection, type Live, parseInput, type Provider, type Stop, type Turn } from "./types";

type Item = OpenAI.Responses.ResponseInputItem;

export function itemsFor(turns: Turn[]): Item[] {
  return turns.flatMap((t): Item[] => {
    if (t.role === "user") {
      if (!t.images?.length) return [{ role: "user", content: t.text }];
      const pictures = t.images.map((data) => ({ type: "input_image" as const, image_url: `data:image/jpeg;base64,${data}`, detail: "auto" as const }));
      return [{ role: "user", content: [...pictures, { type: "input_text", text: t.text }] }];
    }
    if (t.role === "tool") return t.answers.map((a) => ({ type: "function_call_output", call_id: a.callId, output: a.isError ? `Error: ${a.output}` : a.output || "(empty)" }));
    if (Array.isArray(t.raw) && t.raw.length) return t.raw as Item[];
    return t.parts.flatMap((p): Item[] =>
      p.type === "tool_call"
        ? [{ type: "function_call", call_id: p.id, name: p.name, arguments: JSON.stringify(p.input) }]
        : p.type !== "image" && p.text.trim()
          ? [{ role: "assistant", content: p.text }]
          : [],
    );
  });
}

/** Chat models that can call tools: no pictures, sound, search or old text models. */
const USABLE = /^(gpt-[4-9]|o[3-9])/;
const OTHER = /image|audio|realtime|transcribe|tts|search|instruct|embedding|moderation|deep-research/;
/** gpt-4 models do not reason, and refuse a request that asks for their reasoning. */
const REASONS = /^(gpt-[5-9]|o[3-9])/;

export function openai(c: Connection): Provider {
  const client = new OpenAI({ apiKey: c.apiKey ?? "", organization: null, project: null, baseURL: c.baseUrl ?? "https://api.openai.com/v1", maxRetries: 2 });
  return {
    async models() {
      const out = [];
      for await (const m of client.models.list()) if (USABLE.test(m.id) && !OTHER.test(m.id)) out.push(describe("openai", { id: m.id }));
      return out.sort((a, b) => Number(!a.price) - Number(!b.price) || b.id.localeCompare(a.id, "en", { numeric: true }));
    },
    async ask({ model, system, tools, turns, chatId, signal }: AskInput, live: Live) {
      const stream = await client.responses.create(
        {
          model: model.id,
          instructions: system,
          input: itemsFor(turns),
          tools: tools.map((t) => ({ type: "function" as const, name: t.name, description: t.description, parameters: t.schema, strict: false })),
          max_output_tokens: Math.min(64_000, model.maxOutput ?? 32_000),
          // Nothing stays at OpenAI: its reasoning comes back encrypted and goes along with the next request.
          store: false,
          ...(REASONS.test(model.id) ? { include: ["reasoning.encrypted_content" as const] } : {}),
          prompt_cache_key: chatId,
          stream: true,
        },
        { signal },
      );
      const items: OpenAI.Responses.ResponseOutputItem[] = [];
      let done: OpenAI.Responses.Response | null = null;
      for await (const e of stream) {
        if (e.type === "response.output_text.delta" || e.type === "response.refusal.delta") live({ type: "text", text: e.delta });
        else if (e.type === "response.output_item.done") items.push(e.item);
        else if (e.type === "response.completed" || e.type === "response.incomplete") done = e.response;
        else if (e.type === "response.failed") throw new Error(e.response.error?.message ?? "OpenAI could not finish the answer.");
        else if (e.type === "error") throw new Error(e.message);
      }
      if (!done) throw new Error("The connection to OpenAI ended before the answer was complete.");
      let refused = false;
      const parts = items.flatMap((i): AiPart[] => {
        if (i.type === "function_call") return [{ type: "tool_call", id: i.call_id, name: i.name, input: parseInput(i.arguments) }];
        if (i.type !== "message") return [];
        return i.content.flatMap((p): AiPart[] => {
          if (p.type === "refusal") refused = true;
          const text = p.type === "refusal" ? p.refusal : p.text;
          return text ? [{ type: "text", text }] : [];
        });
      });
      const u = done.usage;
      const cached = u?.input_tokens_details?.cached_tokens ?? 0;
      const cacheWrite = u?.input_tokens_details?.cache_write_tokens ?? 0;
      const why = done.incomplete_details?.reason;
      const stop: Stop =
        done.status === "incomplete" ? (why === "content_filter" ? "refusal" : "length") : refused ? "refusal" : parts.some((p) => p.type === "tool_call") ? "tools" : "end";
      return { parts, raw: items, usage: { input: Math.max(0, (u?.input_tokens ?? 0) - cached - cacheWrite), cached, cacheWrite, output: u?.output_tokens ?? 0 }, stop };
    },
  };
}
