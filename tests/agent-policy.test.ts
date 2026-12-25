import { describe, expect, it, vi } from "vitest";
import { ASK_FIRST, DENIED, isDangerous, needsPassword, policyOf, READS } from "@/server/agent/policy";

vi.hoisted(() => {
  process.env.BETTER_AUTH_SECRET ??= "test-secret-of-32-characters-long";
  process.env.DATABASE_URL ??= "postgres://localhost/none";
});
vi.mock("server-only", () => ({}));
vi.mock("@/server/db", async () => ({ db: {}, sql: {}, schema: await import("@/server/db/schema") }));
const { apiRoutes } = await import("@/server/api");

const key = (r: { method: string; path: string }) => `${r.method} ${r.path}`;
const all = new Set(apiRoutes.map(key));

describe("what the AI agent may do", () => {
  it("has a decision for every GET operation", () => {
    const unsorted = apiRoutes.filter((r) => r.method === "GET" && policyOf(r) === "deny" && !DENIED.has(key(r)) && !r.path.includes("/terminal") && !r.produces);
    expect(unsorted.map((r) => r.path)).toEqual([]);
  });

  it("names only operations that exist", () => {
    for (const path of [...READS, ...ASK_FIRST]) expect(all, path).toContain(`GET ${path}`);
    for (const k of DENIED) expect(all, k).toContain(k);
  });

  it("never runs a change without asking", () => {
    for (const r of apiRoutes) if (r.method !== "GET") expect(policyOf(r), key(r)).not.toBe("read");
  });

  it("never reads operations that need the right to see secrets", () => {
    for (const r of apiRoutes) if (r.needs.includes("variables.view-secrets")) expect(policyOf(r), key(r)).toBe("deny");
  });

  it("asks for the password where the dashboard does, in red", () => {
    const locked = apiRoutes.filter(needsPassword);
    expect(locked).toHaveLength(6);
    for (const r of locked) expect(isDangerous(r, null)).toBe(true);
  });
});
