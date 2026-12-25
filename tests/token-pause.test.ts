import { beforeEach, expect, it, vi } from "vitest";

const state = vi.hoisted(() => ({ row: null as Record<string, unknown> | null }));
vi.mock("@/server/db", async () => {
  const schema = await import("@/server/db/schema");
  const db = {
    select: () => ({ from: () => ({ where: async () => (state.row ? [state.row] : []) }) }),
    update: () => ({ set: () => ({ where: async () => [] }) }),
  };
  return { db, schema };
});
vi.mock("@/server/permissions", () => ({ memberAccess: async () => ({ roleId: "owner", permissions: new Set(["projects.view"]), projectIds: null }) }));
vi.mock("@/server/proxy/trusted-proxies", () => ({ dashboardVisitorIp: async () => null }));

const { authenticateToken } = await import("@/server/api-auth");
const ask = (opts = {}) => authenticateToken(new Request("http://x", { headers: { authorization: "Bearer srv_x" } }), opts);

beforeEach(() => {
  state.row = { id: "t", organizationId: "o", userId: "u", scopes: ["projects.view"], projectIds: null, expiresAt: null, lastUsedAt: new Date(), pausedAt: null };
});

it("refuses a paused token, also through a link Serve signed for it", async () => {
  expect((await ask()).auth?.tokenId).toBe("t");
  state.row!.pausedAt = new Date();
  for (const opts of [{}, { tokenId: "t" }]) {
    const { error } = await ask(opts);
    expect(error?.status).toBe(401);
    expect(await error?.json()).toEqual({ error: "This token is paused" });
  }
});
