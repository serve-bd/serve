import type { AiKind, AiModel, AiPart, AiTokens, AiTool } from "@/lib/ai";

/** How to reach an AI company: the same for every kind. */
export type Connection = {
  kind: AiKind;
  apiKey: string | null;
  baseUrl: string | null;
  /** Only when a Root admin saved the address: requests may go to private addresses. */
  allowPrivate: boolean;
};

export type ToolAnswer = { callId: string; name: string; output: string; isError: boolean };

/** The conversation in Serve's own form. `raw`: the provider's own answer, only when the same provider and model gets it back. */
export type Turn =
  | { role: "user"; text: string /** JPEGs in base64. */; images?: string[] }
  | { role: "assistant"; parts: AiPart[]; raw: unknown | null }
  | { role: "tool"; answers: ToolAnswer[] };

export type AskInput = {
  model: AiModel;
  system: string;
  tools: AiTool[];
  turns: Turn[];
  /** Groups requests of one chat, for providers that place their cache by it. */
  chatId: string;
  signal: AbortSignal;
};

/** Text as it is written. A note is what the AI says between steps. */
export type Live = (delta: { type: "text" | "note"; text: string }) => void;

/**
 * Why the AI stopped. Tools run on "tools" only: in every other case a tool call in the answer
 * can be cut off or refused.
 */
export type Stop = "end" | "tools" | "length" | "refusal" | "context";

export type Answer = { parts: AiPart[]; raw: unknown; usage: AiTokens; stop: Stop };

export type Provider = {
  ask: (input: AskInput, live: Live) => Promise<Answer>;
  /** The models the key can use. Costs nothing: also the test of a key. */
  models: () => Promise<AiModel[]>;
};

/** What a tool call holds when the AI wrote broken JSON: no tool takes it, so the AI gets an error and tries again. */
export const BROKEN_INPUT = "INVALID_JSON";

export function parseInput(json: string): Record<string, unknown> {
  if (!json.trim()) return {};
  try {
    const v: unknown = JSON.parse(json);
    if (v && typeof v === "object" && !Array.isArray(v)) return v as Record<string, unknown>;
  } catch {
    // Told to the AI below.
  }
  return { [BROKEN_INPUT]: json.slice(0, 2000) };
}
