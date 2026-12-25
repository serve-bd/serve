import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { AiKind, AiPart } from "@/lib/ai";
import type { Connection, Turn } from "@/server/agent/providers/types";
import { type FakeStep, fakeAi } from "./fake-ai";

vi.mock("@/server/db", () => ({ db: {}, sql: {}, schema: {} }));
const { aiErrorMessage, providerFor } = await import("@/server/agent/providers");
const { seesPictures } = await import("@/server/agent/pictures");
const { describe: describeModel } = await import("@/server/agent/prices");

let step: FakeStep = {};
let ai: Awaited<ReturnType<typeof fakeAi>>;
beforeAll(async () => {
  ai = await fakeAi(() => step);
});
afterAll(() => ai.close());
beforeEach(() => {
  ai.requests.length = 0;
});

const MODEL: Record<AiKind, string> = { anthropic: "claude-opus-5-6", openai: "gpt-6.2-sol", deepseek: "deepseek-v4-pro", ollama: "fake/model", compatible: "fake/model" };
const connection = (kind: AiKind, apiKey = "test-key"): Connection => ({ kind, apiKey, baseUrl: kind === "anthropic" ? ai.url : `${ai.url}/v1`, allowPrivate: true });
const tools = [{ name: "get_service", description: "One service", schema: { type: "object", properties: { serviceId: { type: "string" } } } }];

async function ask(kind: AiKind, turns: Turn[] = [{ role: "user", text: "hi" }]) {
  let live = "";
  const model = { ...describeModel(kind, { id: MODEL[kind] }), adaptive: kind === "anthropic", effort: kind === "anthropic" };
  const answer = await providerFor(connection(kind)).ask({ model, system: "You help.", tools, turns, chatId: "c1", signal: new AbortController().signal }, (d) => {
    if (d.type === "text") live += d.text;
  });
  return { ...answer, live };
}
const plain = (parts: AiPart[]) => parts.map((p) => (p.type === "tool_call" ? { name: p.name, input: p.input } : p));

describe.each(["anthropic", "openai", "deepseek", "ollama", "compatible"] as const)("%s", (kind) => {
  it("gives text, tool calls, tokens and why it stopped", async () => {
    step = {
      text: "I look at the service first.",
      calls: [
        { name: "get_service", input: { serviceId: "a" } },
        { name: "get_service", input: { serviceId: "b" } },
      ],
    };
    const r = await ask(kind);
    expect(r.live).toBe(step.text);
    expect(plain(r.parts)).toEqual([
      { type: "text", text: step.text },
      { name: "get_service", input: { serviceId: "a" } },
      { name: "get_service", input: { serviceId: "b" } },
    ]);
    expect(r.stop).toBe("tools");
    expect(r.usage.input + r.usage.cacheWrite).toBe(110);
    expect(r.usage).toMatchObject({ cached: 50, output: 20 });
  });

  it("sends its own answer back unchanged, then the tool's answer", async () => {
    step = { text: "Looking.", calls: [{ name: "get_service", input: { serviceId: "a" } }] };
    const first = await ask(kind);
    const call = first.parts.find((p) => p.type === "tool_call")!;
    step = { text: "It runs." };
    const raw = JSON.parse(JSON.stringify(first.raw));
    const second = await ask(kind, [
      { role: "user", text: "hi" },
      { role: "assistant", parts: first.parts, raw },
      { role: "tool", answers: [{ callId: call.id, name: call.name, output: "running", isError: false }] },
    ]);
    expect(second.stop).toBe("end");
    const sent = JSON.stringify(ai.requests[1].body);
    for (const item of Array.isArray(raw) ? raw : [raw]) expect(sent).toContain(JSON.stringify(item));
    expect(sent).toContain(call.id);
    expect(sent).toContain("running");
  });

  it("writes another provider's answers in its own form", async () => {
    step = { text: "ok" };
    await ask(kind, [
      { role: "user", text: "hi" },
      {
        role: "assistant",
        raw: null,
        parts: [
          { type: "text", text: "Looking." },
          { type: "tool_call", id: "x1", name: "get_service", input: { serviceId: "a" } },
        ],
      },
      { role: "tool", answers: [{ callId: "x1", name: "get_service", output: "running", isError: false }] },
      { role: "user", text: "and?" },
    ]);
    const sent = JSON.stringify(ai.requests[0].body);
    for (const s of ["Looking.", "x1", "running", "and?"]) expect(sent).toContain(s);
  });

  it("never says 'tools' for an answer that was cut or refused", async () => {
    step = { calls: [{ name: "get_service", input: { serviceId: "a" } }], stop: "length" };
    expect((await ask(kind)).stop).toBe("length");
    step = { calls: [{ name: "get_service", input: { serviceId: "a" } }], stop: "refusal" };
    expect((await ask(kind)).stop).toBe("refusal");
  });

  it("fails when the connection ends in the middle", async () => {
    step = { text: "I was about to say", cut: true };
    await expect(ask(kind)).rejects.toThrow();
  });

  it("explains a wrong key, no credit, too many requests and a long chat", async () => {
    const message = async (s: FakeStep) => {
      step = s;
      return ask(kind).then(
        () => "no error",
        (e) => aiErrorMessage(e, "Test AI"),
      );
    };
    expect(await message({ status: 401 })).toContain("does not accept the API key");
    expect(await message({ status: 402 })).toContain("no credit left");
    expect(await message({ status: 400, message: "Your credit balance is too low" })).toContain("no credit left");
    expect(await message({ status: 429 })).toContain("too many requests");
    expect(await message({ status: 400, message: "maximum context length is 100" })).toContain("too long");
    expect(await message({ status: 500 })).toContain("has a problem right now");
  });

  it("sends pictures in front of the text", async () => {
    step = { text: "A cat." };
    await ask(kind, [{ role: "user", text: "what is this", images: ["/9j/AAAA", "/9j/BBBB"] }]);
    const sent = JSON.stringify(ai.requests[0].body);
    const at = ["/9j/AAAA", "/9j/BBBB", "what is this"].map((x) => sent.indexOf(x));
    expect(at[0]).toBeGreaterThan(0);
    expect(at).toEqual([...at].sort((a, b) => a - b));
    expect(sent).toContain(kind === "anthropic" ? '"media_type":"image/jpeg"' : "data:image/jpeg;base64,/9j/AAAA");
  });

  it("lists the models of a key, and refuses a wrong one", async () => {
    const listed = await providerFor(connection(kind)).models();
    const mine = listed.find((m) => m.id === MODEL[kind]);
    if (kind === "ollama") expect(mine?.price?.input).toBe(0);
    else expect(mine?.price?.input).toBeGreaterThan(0);
    if (kind === "ollama") expect(mine?.images).toBe(true);
    const e = await providerFor(connection(kind, "wrong"))
      .models()
      .catch((x) => x);
    expect(aiErrorMessage(e, "Test AI")).toContain("does not accept the API key");
  });
});

it("does not reach a private address unless a Root admin saved it", async () => {
  const c = { ...connection("compatible"), allowPrivate: false };
  const e = await providerFor(c)
    .models()
    .catch((x) => x);
  expect(aiErrorMessage(e, "Test AI")).toContain("private network");
  expect(ai.requests).toHaveLength(0);
});

it("knows which models can see pictures", () => {
  const sees = (kind: AiKind, id: string, images?: boolean) => seesPictures(kind, { id, images });
  expect(["gpt-6.2-sol", "gpt-6-luna", "gpt-4o", "gpt-4.1-mini", "o3", "o4-mini"].every((id) => sees("openai", id))).toBe(true);
  expect(["gpt-4", "o3-mini"].some((id) => sees("openai", id))).toBe(false);
  expect(sees("anthropic", "claude-opus-5-6")).toBe(true);
  expect(sees("deepseek", "deepseek-flash")).toBe(true);
  expect(sees("deepseek", "deepseek-v4-pro")).toBe(false);
  expect(sees("compatible", "some/model")).toBe(false);
  expect(sees("compatible", "some/model", true)).toBe(true);
});

it("counts Ollama's models as free, so a monthly limit does not lock them out", () => {
  expect(describeModel("ollama", { id: "qwen3:32b" })).toMatchObject({ label: "qwen3:32b", context: 64_000, price: { input: 0, output: 0 } });
});
