/** Shapes the agent's page, its server code and its tables share. */

export type AiKind = "anthropic" | "openai" | "deepseek" | "ollama" | "compatible";

export const AI_KINDS: { value: AiKind; label: string; description: string; keyUrl?: string }[] = [
  { value: "anthropic", label: "Anthropic", description: "Claude models", keyUrl: "https://platform.claude.com/settings/keys" },
  { value: "openai", label: "OpenAI", description: "GPT models", keyUrl: "https://platform.openai.com/api-keys" },
  { value: "deepseek", label: "DeepSeek", description: "DeepSeek models", keyUrl: "https://platform.deepseek.com/api_keys" },
  { value: "ollama", label: "Ollama", description: "Models on your own computer or server, free" },
  { value: "compatible", label: "Other address", description: "OpenRouter, vLLM, LM Studio: anything with OpenAI's chat API" },
];

/** Reached at an address the admin types. The key is optional there. */
export const ownAddress = (kind: AiKind) => kind === "ollama" || kind === "compatible";

export const aiKindLabel = (kind: string) => AI_KINDS.find((k) => k.value === kind)?.label ?? kind;

type AiRates = { input: number; cached: number; cacheWrite: number; output: number };
/** Dollars per million tokens. `long`: other rates once a request reads more than `over` tokens. */
export type AiPrice = AiRates & { long?: AiRates & { over: number } };

export type AiModel = {
  id: string;
  label: string;
  /** Tokens the model can read at once. */
  context: number;
  maxOutput?: number;
  /** Null: not known, so its cost is not either. */
  price: AiPrice | null;
  /** What the provider's model list says it accepts (Anthropic). */
  adaptive?: boolean;
  effort?: boolean;
  /** Whether it can look at pictures, when the provider or an admin says so. */
  images?: boolean;
};

export type AiMode = "ask" | "read";
/** idle: your turn. waiting: a change waits for Allow. interrupted: Serve restarted in the middle. */
export type AiStatus = "idle" | "running" | "waiting" | "interrupted" | "failed";
export type AiCallStatus = "pending" | "allowed" | "denied" | "running" | "done" | "failed";

export type AiTool = { name: string; description: string; schema: Record<string, unknown> };

export type AiToolCallPart = { type: "tool_call"; id: string; name: string; input: Record<string, unknown> };
/** A picture the person added; its data is stored apart. */
export type AiImagePart = { type: "image"; id: string };
export type AiPart = AiImagePart | { type: "text"; text: string } | { type: "note"; text: string } | AiToolCallPart;

/** What a step or an approval card shows. Written by Serve from the real call, never by the AI. */
export type AiPreview = {
  title: string;
  /** What it touches, like "bot in Slash Commands". */
  target: string | null;
  /** "POST /services/abc/deploy" */
  request: string | null;
  /** It deletes something: the card is red. */
  danger: boolean;
  /** Needs the person's password, as the same button in the dashboard does. */
  password: boolean;
  lines: { key: string; before?: string; after: string }[];
};

export type AiCallView = { id: string; name: string; status: AiCallStatus; preview: AiPreview | null; output: string | null };
export type AiMessageView = { id: string; role: "user" | "assistant" | "summary"; parts: AiPart[]; calls: AiCallView[]; createdAt: string };
export type AiChatView = {
  id: string;
  title: string;
  mode: AiMode;
  providerId: string | null;
  model: string;
  status: AiStatus;
  error: string | null;
  messages: AiMessageView[];
  tokens: number;
  cost: number | null;
};

/** Models a chat can pick, grouped by their provider. */
export type AiChoice = { providerId: string; providerName: string; models: { id: string; label: string; images: boolean }[] };

export type AiTokens = { input: number; cached: number; cacheWrite: number; output: number };

/** Tokens into dollars; null without a price. `input` counts only tokens not read from or written to the cache. */
export function aiCost(price: AiPrice | null | undefined, u: AiTokens) {
  if (!price) return null;
  const p = price.long && u.input + u.cached + u.cacheWrite > price.long.over ? price.long : price;
  return (u.input * p.input + u.cached * p.cached + u.cacheWrite * p.cacheWrite + u.output * p.output) / 1_000_000;
}

export function formatCost(dollars: number) {
  if (dollars > 0 && dollars < 0.01) return "under $0.01";
  return `$${dollars.toFixed(2)}`;
}

export function formatTokens(n: number) {
  return n >= 1_000_000 ? `${(n / 1_000_000).toFixed(1)}M` : n >= 10_000 ? `${Math.round(n / 1000)}k` : n.toLocaleString("en-US");
}
