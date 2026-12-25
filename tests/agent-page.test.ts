import { describe, expect, it, vi } from "vitest";
import type { AiCallView, AiChatView, AiMessageView } from "@/lib/ai";

vi.mock("@/server/actions/reauth", () => ({}));
const { reduce } = await import("@/components/agent/use-chat");
const { blocksOf, sameCalls } = await import("@/components/agent/messages");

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
