import { describe, expect, it, vi } from "vitest";
import type { AiCallView, AiChatView, AiMessageView } from "@/lib/ai";

vi.mock("@/server/actions/reauth", () => ({}));
const { reduce } = await import("@/components/agent/use-chat");
const { blocksOf, isCodeLine, sameCalls, stepGroups } = await import("@/components/agent/messages");

const call = (id: string, status: AiCallView["status"], request: string): AiCallView => ({
  id,
  name: "call_api",
  status,
  preview: { title: id, target: null, request, danger: false, password: false, lines: [] },
  output: null,
});
const user = (id: string, text: string): AiMessageView => ({ id, role: "user", parts: [{ type: "text", text }], calls: [], createdAt: "" });
const message = (id: string, calls: AiCallView[], text = ""): AiMessageView => ({
  id,
  role: "assistant",
  parts: [{ type: "text", text }, ...calls.map((c) => ({ type: "tool_call" as const, id: c.id, name: c.name, input: {} }))],
  calls,
  createdAt: "",
});
const chat: AiChatView = { id: "c", title: "", mode: "ask", providerId: null, model: "m", status: "running", error: null, messages: [], tokens: 0, cost: null };

describe("the agent's page", () => {
  it("folds look-ups together, and gives every change its own card", () => {
    const blocks = blocksOf([
      user("u", "hi"),
      message("a", [call("1", "done", "GET /projects"), call("2", "failed", "GET /x")]),
      message("b", [call("3", "running", "GET /y"), call("4", "pending", "GET /data"), call("5", "done", "DELETE /z")]),
    ]);
    expect(blocks.map((b) => (b.type === "steps" ? b.calls.map((c) => c.id).join("") : b.type === "card" ? `card ${b.call.id}` : b.type))).toEqual([
      "user",
      "123",
      "card 4",
      "card 5",
    ]);
  });

  it("makes one line of the same look-up, with its last answer", () => {
    const log = (id: string, status: AiCallView["status"]) => ({
      ...call(id, status, "GET /deployments/d/logs"),
      preview: { ...call("log", status, "GET /deployments/d/logs").preview! },
    });
    const steps = sameCalls([log("1", "done"), log("2", "done"), call("3", "done", "GET /y"), log("4", "running"), log("5", "failed")]);
    expect(steps.map((s) => `${s.call.id}x${s.times}`)).toEqual(["4x3", "3x1", "5x1"]);
  });

  it("replaces live text by the saved message, and updates a message in place", () => {
    let s = reduce({ chat: null, live: [], missing: false }, { type: "chat", chat });
    s = reduce(s, { type: "message", message: user("u", "hi") });
    s = reduce(s, { type: "live", kind: "text", text: "Hel" });
    s = reduce(s, { type: "live", kind: "text", text: "lo" });
    expect(s.live).toEqual([{ kind: "text", text: "Hello" }]);
    s = reduce(s, { type: "message", message: message("a", [], "Hello") });
    expect(s.live).toEqual([]);
    s = reduce(s, { type: "message", message: message("a", [], "Hello again") });
    expect(s.chat?.messages.map((m) => m.id)).toEqual(["u", "a"]);
  });
});

describe("isCodeLine", () => {
  it("draws commands, files and long texts as code, and changes as before and after", () => {
    expect(isCodeLine({ key: "command", after: "ls" })).toBe(true);
    expect(isCodeLine({ key: "compose.content", after: "services: {}" })).toBe(true);
    expect(isCodeLine({ key: "note", after: "a\nb" })).toBe(true);
    expect(isCodeLine({ key: "timeoutSeconds", after: "50" })).toBe(false);
    expect(isCodeLine({ key: "command", before: "a", after: "b" })).toBe(false);
  });
});

describe("steps", () => {
  const command = (id: string, target: string, text: string, status: AiCallView["status"] = "done"): AiCallView => {
    const c = call(id, status, "POST /services/s/exec");
    return { ...c, preview: { ...c.preview!, title: "Run a command in a container", target, lines: [{ key: "command", after: text }] } };
  };

  it("folds allowed commands and tests with the look-ups, and leaves changes and failures in sight", () => {
    const shown = blocksOf([
      message("a", [
        call("1", "done", "GET /projects"),
        call("2", "done", "POST /registries/r/test"),
        command("3", "bot", "ls"),
        call("4", "done", "POST /services/s/deploy"),
        command("5", "bot", "curl x", "failed"),
        command("6", "bot", "rm x", "pending"),
        call("7", "done", "POST /servers/s/validate"),
      ]),
    ]).map((b) => (b.type === "steps" ? b.calls.map((c) => c.id).join("") : b.type === "card" ? `card ${b.call.id}` : b.type));
    expect(shown).toEqual(["123", "card 4", "card 5", "card 6", "card 7"]);
    const risky = command("8", "bot", "x");
    expect(blocksOf([message("a", [{ ...risky, preview: { ...risky.preview!, danger: true } }])])[0].type).toBe("card");
  });

  it("puts commands of one container together, and never joins two different commands", () => {
    const steps = sameCalls([
      call("1", "done", "GET /a"),
      call("2", "done", "GET /b"),
      command("3", "bot", "ls"),
      command("4", "bot", "env"),
      command("5", "web", "ls"),
      command("6", "web", "ls"),
    ]);
    expect(stepGroups(steps).map((g) => `${g.kind} ${g.steps.map((s) => `${s.call.id}x${s.times}`).join(" ")}`)).toEqual(["look-ups 1x1 2x1", "commands 3x1 4x1", "commands 6x2"]);
  });
});
