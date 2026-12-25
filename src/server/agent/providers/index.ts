import Anthropic from "@anthropic-ai/sdk";
import OpenAI from "openai";
import { UserError } from "@/server/action";
import { PublicFetchError } from "@/server/net/public-fetch";
import { anthropic } from "./anthropic";
import { compatible } from "./compatible";
import { openai } from "./openai";
import type { Connection, Provider } from "./types";

export const providerFor = (c: Connection): Provider => (c.kind === "anthropic" ? anthropic(c) : c.kind === "openai" ? openai(c) : compatible(c));

/** An AI company's error in plain words. `name`: the connection it came from. */
export function aiErrorMessage(e: unknown, name: string): string {
  if (e instanceof UserError || e instanceof PublicFetchError) return e.message;
  if (e instanceof Anthropic.APIError || e instanceof OpenAI.APIError) {
    // The library hides why a connection failed in its cause.
    const cause = (e as Error).cause;
    if (cause instanceof PublicFetchError) return cause.message;
    const text = String(e.message ?? "").slice(0, 400);
    if (/credit balance|insufficient[ _](balance|quota|credits)|billing/i.test(text) || e.status === 402)
      return `${name} says there is no credit left. Add credit in your account there.`;
    if (e.status === 401) return `${name} does not accept the API key. Check it in Integrations → AI providers.`;
    if (e.status === 403) return `The API key of ${name} may not do this: ${text}`;
    if (e.status === 404) return `${name} does not know this model or address: ${text}`;
    if (e.status === 413 || /context (length|window)|too long|maximum context|too many tokens/i.test(text)) return "This chat is too long for the model. Start a new chat.";
    if (e.status === 429) return `${name} says there are too many requests now. Wait a minute, then continue.`;
    if (e.status === 529 || (e.status ?? 0) >= 500) return `${name} has a problem right now. Wait a minute, then continue.`;
    if (e.status) return `${name} refused the request: ${text}`;
    return `Serve could not reach ${name}. Check the address and the connection.`;
  }
  return e instanceof Error ? e.message.slice(0, 400) : "Something went wrong with the AI.";
}
