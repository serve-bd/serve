import Anthropic from "@anthropic-ai/sdk";
import type { AiPart } from "@/lib/ai";
import { describe } from "../prices";
import { type AskInput, BROKEN_INPUT, type Connection, type Live, type Provider, type Stop, type Turn } from "./types";

type Param = Anthropic.Beta.BetaMessageParam;

/** Models that return their notes between steps as thinking blocks of their own. */
const UPDATES = /^claude-(fable-5|mythos-5|opus-5-[5-9]|sonnet-5-[5-9])/;

export function messagesFor(turns: Turn[]): Param[] {
  return turns.flatMap((t): Param[] => {
    if (t.role === "user") {
      if (!t.images?.length) return [{ role: "user", content: t.text }];
      const pictures = t.images.map((data) => ({ type: "image" as const, source: { type: "base64" as const, media_type: "image/jpeg" as const, data } }));
      return [{ role: "user", content: [...pictures, { type: "text", text: t.text }] }];
    }
    if (t.role === "tool")
      return [{ role: "user", content: t.answers.map((a) => ({ type: "tool_result" as const, tool_use_id: a.callId, content: a.output || "(empty)", is_error: a.isError })) }];
    if (Array.isArray(t.raw) && t.raw.length) return [{ role: "assistant", content: t.raw as Anthropic.Beta.BetaContentBlockParam[] }];
    const content = t.parts.flatMap((p): Anthropic.Beta.BetaContentBlockParam[] =>
      p.type === "tool_call" ? [{ type: "tool_use", id: p.id, name: p.name, input: p.input }] : p.type !== "image" && p.text.trim() ? [{ type: "text", text: p.text }] : [],
    );
    return content.length ? [{ role: "assistant", content }] : [];
  });
}

const STOPS: Record<string, Stop> = { tool_use: "tools", max_tokens: "length", refusal: "refusal", schema_enforcement_failed: "refusal", model_context_window_exceeded: "context" };

export function anthropic(c: Connection): Provider {
  const client = new Anthropic({ apiKey: c.apiKey, authToken: null, baseURL: c.baseUrl ?? "https://api.anthropic.com", maxRetries: 2 });
  return {
    async models() {
      const out = [];
      for await (const m of client.models.list({ limit: 100 })) {
        out.push(
          describe("anthropic", {
            id: m.id,
            label: m.display_name,
            context: m.max_input_tokens ?? undefined,
            maxOutput: m.max_tokens ?? undefined,
            adaptive: !!m.capabilities?.thinking?.types?.adaptive?.supported,
            effort: !!m.capabilities?.effort?.supported,
            images: m.capabilities?.image_input?.supported,
          }),
        );
      }
      return out;
    },
    async ask({ model, system, tools, turns, signal }: AskInput, live: Live) {
      const updates = UPDATES.test(model.id);
      const stream = client.beta.messages.stream(
        {
          model: model.id,
          max_tokens: Math.min(64_000, model.maxOutput ?? 64_000),
          system,
          // Caches everything up to the last message; the next step reads it at a tenth of the price or less.
          cache_control: { type: "ephemeral" },
          messages: messagesFor(turns),
          tools: tools.map((t) => ({ name: t.name, description: t.description, input_schema: t.schema as Anthropic.Beta.BetaTool.InputSchema, eager_input_streaming: true })),
          ...(model.adaptive
            ? { thinking: { type: "adaptive" as const, block_binding: { prefix_mismatch_behavior: "drop_block" as const }, ...(updates ? { display: "updates" as const } : {}) } }
            : {}),
          ...(model.effort ? { output_config: { effort: "medium" as const } } : {}),
          // A request the safety check of one model declines goes to another Claude model.
          ...(model.adaptive ? { fallbacks: "default" as const } : {}),
          betas: model.adaptive
            ? ["thinking-binding-controls-2026-08-01", "server-side-fallback-2026-07-01", ...(updates ? ["thinking-display-updates-2026-08-18"] : [])]
            : undefined,
        },
        { signal },
      );
      stream.on("text", (text) => live({ type: "text", text }));
      if (updates) stream.on("thinking", (text) => live({ type: "note", text }));
      const m = await stream.finalMessage();
      const parts = m.content.flatMap((b): AiPart[] => {
        if (b.type === "text") return b.text ? [{ type: "text", text: b.text }] : [];
        if (b.type === "thinking") return updates && b.thinking ? [{ type: "note", text: b.thinking }] : [];
        if (b.type !== "tool_use") return [];
        const input = b.input && typeof b.input === "object" && !Array.isArray(b.input) ? (b.input as Record<string, unknown>) : { [BROKEN_INPUT]: String(b.input) };
        return [{ type: "tool_call", id: b.id, name: b.name, input }];
      });
      const u = m.usage;
      return {
        parts,
        raw: m.content,
        usage: { input: u.input_tokens, cached: u.cache_read_input_tokens ?? 0, cacheWrite: u.cache_creation_input_tokens ?? 0, output: u.output_tokens },
        stop: STOPS[m.stop_reason ?? ""] ?? "end",
      };
    },
  };
}
