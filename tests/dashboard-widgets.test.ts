import { describe, expect, it, vi } from "vitest";
import { newWidget, type WidgetType } from "@/lib/dashboard";
import type { Permission } from "@/lib/permissions";
import type { OrgContext } from "@/server/auth";
import { widgetData } from "@/server/dashboard-widgets";

// The module needs an address to load; nothing connects to it.
vi.hoisted(() => {
  process.env.DATABASE_URL ??= "postgres://localhost:1/none";
});

// Without projects nothing is read from the database: null means refused, a value means allowed.
const load = (permissions: Permission[], ...types: WidgetType[]) => {
  const items = types.map((t) => ({ ...newWidget(t), id: t }));
  const ctx = { org: { id: "org" }, user: { id: "me" }, projectIds: [], can: (p: Permission) => permissions.includes(p), canAccessProject: () => false } as unknown as OrgContext;
  return widgetData(ctx, { version: 2, rows: [{ id: "r", columns: [{ id: "c", width: 1, items }] }] }, []);
};

describe("overview widgets", () => {
  it("need the permission of the page they sum up", async () => {
    const refused = await load(["projects.view"], "backups", "traffic", "ai");
    expect(refused.backups).toBeNull();
    expect(refused.traffic.traffic).toBeNull();
    expect(refused.ai).toBeNull();
    const allowed = await load(["databases.backups", "logs.view"], "backups", "traffic");
    expect(allowed.backups).toEqual([]);
    expect(allowed.traffic.traffic).toMatchObject({ requests: 0, hasDomains: false });
  });
});
