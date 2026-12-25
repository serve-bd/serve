import OpenAI from "openai";
import type { AiModel, AiPart, AiPrice, AiTokens } from "@/lib/ai";
import { describe } from "../prices";
import { ownAddressFetch } from "./http";
import { type AskInput, type Connection, type Live, parseInput, type Provider, type Stop, type Turn } from "./types";

type Message = OpenAI.Chat.ChatCompletionMessageParam;
/** What reasoning models add to the chat API: DeepSeek refuses a tool answer without its reasoning, OpenRouter passes others' on. */
type Extra = { reasoning_content?: string | null; reasoning_details?: unknown[] | null };

export function chatFor(system: string, turns: Turn[]): Message[] {
  const out: Message[] = [{ role: "system", content: system }];
  for (const t of turns) {
    if (t.role === "user") {
      const pictures = (t.images ?? []).map((data) => ({ type: "image_url" as const, image_url: { url: `data:image/jpeg;base64,${data}` } }));
      out.push({ role: "user", content: pictures.length ? [...pictures, { type: "text", text: t.text }] : t.text });
    } else if (t.role === "tool") for (const a of t.answers) out.push({ role: "tool", tool_call_id: a.callId, content: a.isError ? `Error: ${a.output}` : a.output || "(empty)" });
    else if (t.raw && typeof t.raw === "object") out.push(t.raw as Message);
    else {
      const text = t.parts.flatMap((p) => ("text" in p ? [p.text] : [])).join("\n\n");
      const calls = t.parts.flatMap((p) =>
        p.type === "tool_call" ? [{ id: p.id, type: "function" as const, function: { name: p.name, arguments: JSON.stringify(p.input) } }] : [],
      );
      if (text || calls.length) out.push({ role: "assistant", content: text || null, ...(calls.length ? { tool_calls: calls } : {}) });
    }
  }
  return out;
}

const STOPS: Record<string, Stop> = { length: "length", content_filter: "refusal", insufficient_system_resource: "length" };

/** What an address says about its models: OpenRouter gives prices and sizes, others only names. */
function listed(m: Record<string, unknown>): Pick<AiModel, "id"> & Partial<AiModel> {
  const p = m.pricing as Record<string, string> | undefined;
  const rate = (v: string | undefined) => (v !== undefined && Number.isFinite(Number(v)) && Number(v) >= 0 ? Number(v) * 1_000_000 : null);
  const input = rate(p?.prompt);
  const output = rate(p?.completion);
  const price: AiPrice | null =
    input !== null && output !== null ? { input, output, cached: rate(p?.input_cache_read) ?? input, cacheWrite: rate(p?.input_cache_write) ?? input } : null;
  const context = Number(m.context_length ?? m.max_model_len);
  const takes = (m.architecture as { input_modalities?: unknown } | undefined)?.input_modalities;
  const images = Array.isArray(takes) ? takes.includes("image") : undefined;
  return { id: String(m.id), label: typeof m.name === "string" ? m.name : undefined, context: context > 0 ? context : undefined, price, images };
}

/** Ollama's model list does not say what a model can do; its own API does. */
async function ollamaSees(c: Connection, model: string): Promise<boolean | undefined> {
  try {
    const res = await ownAddressFetch(c.allowPrivate)(`${c.baseUrl?.replace(/\/v1$/, "")}/api/show`, {
      method: "POST",
      headers: { "content-type": "application/json", ...(c.apiKey ? { authorization: `Bearer ${c.apiKey}` } : {}) },
      body: JSON.stringify({ model }),
      signal: AbortSignal.timeout(10_000),
    });
    const { capabilities } = (await res.json()) as { capabilities?: unknown };
    return Array.isArray(capabilities) ? capabilities.includes("vision") : undefined;
  } catch {
    // Not known: an admin can say it in the model's settings.
  }
}

export function compatible(c: Connection): Provider {
  const deepseek = c.kind === "deepseek";
  const client = new OpenAI({
    apiKey: c.apiKey ?? "none",
    organization: null,
    project: null,
    baseURL: c.baseUrl ?? "https://api.deepseek.com",
    maxRetries: 2,
    ...(c.apiKey ? {} : { defaultHeaders: { Authorization: null } }),
    ...(c.baseUrl ? { fetch: ownAddressFetch(c.allowPrivate) } : {}),
  });
  return {
    async models() {
      const out: AiModel[] = [];
      for await (const m of client.models.list()) out.push(describe(c.kind, listed(m as unknown as Record<string, unknown>)));
      if (c.kind !== "ollama") return out;
      return Promise.all(out.map(async (m) => ({ ...m, images: await ollamaSees(c, m.id) })));
    },
    async ask({ model, system, tools, turns, signal }: AskInput, live: Live) {
      const messages = chatFor(system, turns);
      const stream = await client.chat.completions.create(
        {
          model: model.id,
          messages,
          ...(tools.length ? { tools: tools.map((t) => ({ type: "function" as const, function: { name: t.name, description: t.description, parameters: t.schema } })) } : {}),
          ...(deepseek ? { max_tokens: 64_000 } : {}),
          stream: true,
          stream_options: { include_usage: true },
        },
        { signal },
      );
      let text = "";
      let reasoning = "";
      const details: unknown[] = [];
      const calls: { id: string; name: string; args: string }[] = [];
      let finish: string | null = null;
      let usage: AiTokens | null = null;
      for await (const chunk of stream) {
        const u = chunk.usage as (OpenAI.CompletionUsage & { prompt_cache_hit_tokens?: number }) | null | undefined;
        if (u) {
          const cached = u.prompt_tokens_details?.cached_tokens ?? u.prompt_cache_hit_tokens ?? 0;
          usage = { input: Math.max(0, u.prompt_tokens - cached), cached, cacheWrite: 0, output: u.completion_tokens };
        }
        const choice = chunk.choices?.[0];
        if (!choice) continue;
        const d = choice.delta as typeof choice.delta & Extra;
        if (d?.content) {
          text += d.content;
          live({ type: "text", text: d.content });
        }
        if (d?.reasoning_content) reasoning += d.reasoning_content;
        if (d?.reasoning_details) details.push(...d.reasoning_details);
        for (const [n, t] of (d?.tool_calls ?? []).entries()) {
          const i = t.index ?? n;
          calls[i] ??= { id: "", name: "", args: "" };
          const call = calls[i];
          if (t.id) call.id = t.id;
          if (t.function?.name) call.name = t.function.name;
          call.args += t.function?.arguments ?? "";
        }
        if (choice.finish_reason) finish = choice.finish_reason;
      }
      // An answer without its end was cut off: running its tool calls could run half a command.
      if (!finish) throw new Error("The connection to the AI ended before the answer was complete.");
      const made = calls.filter((x) => x?.name).map((x, i) => ({ ...x, id: x.id || `call_${Date.now()}_${i}` }));
      const raw = {
        role: "assistant",
        content: text || null,
        ...(reasoning ? { reasoning_content: reasoning } : {}),
        ...(details.length ? { reasoning_details: details } : {}),
        ...(made.length ? { tool_calls: made.map((x) => ({ id: x.id, type: "function", function: { name: x.name, arguments: x.args || "{}" } })) } : {}),
      };
      const parts: AiPart[] = [
        ...(text ? [{ type: "text" as const, text }] : []),
        ...made.map((x) => ({ type: "tool_call" as const, id: x.id, name: x.name, input: parseInput(x.args) })),
      ];
      return {
        parts,
        raw,
        // ponytail: about 4 characters a token, for addresses that do not count them.
        usage: usage ?? {
          input: Math.ceil(JSON.stringify(messages, (k, v) => (k === "image_url" ? undefined : v)).length / 4),
          cached: 0,
          cacheWrite: 0,
          output: Math.ceil(JSON.stringify(raw).length / 4),
        },
        stop: STOPS[finish] ?? (made.length ? "tools" : "end"),
      };
    },
  };
}
