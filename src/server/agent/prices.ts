import type { AiKind, AiModel, AiPrice } from "@/lib/ai";

/*
 * List prices in dollars per million tokens, as the providers published them in December 2026.
 * An admin can change them on the AI page. A model that is not here has no price until then.
 */
type Known = { label: string; price: AiPrice; context: number; maxOutput: number };

const claude = (label: string, input: number, output: number, cached: number, context = 1_000_000, maxOutput = 128_000): Known => ({
  label,
  price: { input, output, cached, cacheWrite: input * 1.25 },
  context,
  maxOutput,
});
const LONG_GPT = 272_000;
const gpt = (label: string, short: [number, number, number, number], long?: [number, number, number, number]): Known => {
  const rates = ([input, output, cached, cacheWrite]: [number, number, number, number]) => ({ input, output, cached, cacheWrite });
  return { label, price: { ...rates(short), ...(long ? { long: { ...rates(long), over: LONG_GPT } } : {}) }, context: long ? 1_000_000 : 400_000, maxOutput: 128_000 };
};

const haiku = claude("Claude Haiku 5.5", 0.1, 0.5, 0.01);
const KNOWN: Partial<Record<AiKind, Record<string, Known>>> = {
  anthropic: {
    "claude-opus-5-6": claude("Claude Opus 5.6", 4, 20, 0.2),
    "claude-sonnet-5-6": claude("Claude Sonnet 5.6", 2, 10, 0.1),
    "claude-haiku-5-5": { ...haiku, price: { ...haiku.price, long: { over: 100_000, input: 0.5, output: 2.5, cached: 0.05, cacheWrite: 0.625 } } },
    "claude-fable-5-2": claude("Claude Fable 5.2", 8, 40, 0.2),
    "claude-fable-5-1": claude("Claude Fable 5.1", 10, 50, 0.25),
    "claude-fable-5": claude("Claude Fable 5", 10, 50, 1),
    "claude-opus-5-5": claude("Claude Opus 5.5", 4, 20, 0.2),
    "claude-opus-5": claude("Claude Opus 5", 5, 25, 0.5),
    "claude-opus-4-8": claude("Claude Opus 4.8", 5, 25, 0.5),
    "claude-opus-4-7": claude("Claude Opus 4.7", 5, 25, 0.5),
    "claude-opus-4-6": claude("Claude Opus 4.6", 5, 25, 0.5),
    "claude-sonnet-5-5": claude("Claude Sonnet 5.5", 2, 10, 0.1),
    "claude-sonnet-5": claude("Claude Sonnet 5", 2, 10, 0.2),
    "claude-sonnet-4-6": claude("Claude Sonnet 4.6", 3, 15, 0.3),
    "claude-haiku-4-5": claude("Claude Haiku 4.5", 1, 5, 0.1, 200_000, 64_000),
  },
  openai: {
    "gpt-6.2-sol": gpt("GPT-6.2 Sol", [2, 10, 0.1, 2.5], [4, 15, 0.2, 5]),
    "gpt-6.3-astra": gpt("GPT-6.3 Astra", [8, 40, 0.4, 10], [16, 60, 0.8, 20]),
    "gpt-6.1-terra": gpt("GPT-6.1 Terra", [1, 5, 0.05, 1.25], [2, 7.5, 0.1, 2.5]),
    "gpt-6-luna": gpt("GPT-6 Luna", [0.1, 0.5, 0.01, 0.125], [0.2, 0.75, 0.02, 0.25]),
    "gpt-6.2-astra": gpt("GPT-6.2 Astra", [8, 40, 0.4, 10]),
    "gpt-6-astra": gpt("GPT-6 Astra", [10, 50, 1, 12.5]),
    "gpt-6.1-sol": gpt("GPT-6.1 Sol", [2, 10, 0.1, 2.5]),
    "gpt-6-sol": gpt("GPT-6 Sol", [2, 10, 0.2, 2.5]),
    "gpt-5.6-sol": gpt("GPT-5.6 Sol", [5, 30, 0.5, 6.25]),
    "gpt-5.6-terra": gpt("GPT-5.6 Terra", [2, 12, 0.2, 2.5]),
    "gpt-5.6-luna": gpt("GPT-5.6 Luna", [0.2, 1.2, 0.02, 0.25]),
  },
  // The price of busy hours: at other hours DeepSeek charges half, so the estimate is never too low.
  deepseek: {
    "deepseek-v4-pro": { label: "DeepSeek V4 Pro", price: { input: 1.32, output: 3.96, cached: 0.044, cacheWrite: 1.32 }, context: 1_000_000, maxOutput: 384_000 },
    "deepseek-flash": { label: "DeepSeek Flash", price: { input: 0.3, output: 1.2, cached: 0.006, cacheWrite: 0.3 }, context: 1_000_000, maxOutput: 384_000 },
  },
};

/** Fills in what Serve knows about a model the provider listed: its name, price and size. Dated ids (…-20260401) are the same model. */
export function describe(kind: AiKind, model: Pick<AiModel, "id"> & Partial<AiModel>): AiModel {
  const known = KNOWN[kind]?.[model.id] ?? KNOWN[kind]?.[model.id.replace(/-(\d{8}|\d{4}-\d{2}-\d{2})$/, "")];
  // Runs on the organization's own machine. Ollama does not say how much it reads at once: this is the size its guide advises for agents.
  if (kind === "ollama") return { ...model, label: model.label || model.id, context: model.context || 64_000, price: { input: 0, cached: 0, cacheWrite: 0, output: 0 } };
  return {
    ...model,
    label: model.label || known?.label || model.id,
    context: model.context || known?.context || 128_000,
    maxOutput: model.maxOutput ?? known?.maxOutput,
    price: model.price ?? known?.price ?? null,
  };
}

/** The best first pick of each provider, in order: what a new connection starts with. */
const FIRST: Partial<Record<AiKind, string[]>> = {
  anthropic: ["claude-opus-5-6", "claude-sonnet-5-6", "claude-haiku-5-5"],
  openai: ["gpt-6.2-sol", "gpt-6.3-astra", "gpt-6.1-terra", "gpt-6-luna"],
  deepseek: ["deepseek-v4-pro", "deepseek-flash"],
};

export function startModels(kind: AiKind, listed: AiModel[]) {
  const first = (FIRST[kind] ?? []).flatMap((id) => listed.filter((m) => m.id === id));
  return first.length ? first : listed.slice(0, 5);
}
