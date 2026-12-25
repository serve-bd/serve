import { describe, expect, it, vi } from "vitest";

vi.mock("@/server/db", () => ({ db: {}, schema: {} }));

import { inventoryDifference, versionOfImage } from "@/server/databases/pg-upgrade";

describe("PostgreSQL version upgrade", () => {
  it("finds what the copy lost or got too much", () => {
    const before = "database app UTF8 C\napp: rows public.t 10\napp: sequence public.s 4true\n";
    expect(inventoryDifference(before, before)).toBeNull();
    // Another order is the same content.
    expect(inventoryDifference(before, before.trim().split("\n").reverse().join("\n"))).toBeNull();
    expect(inventoryDifference(before, before.replace("t 10", "t 9"))).toBe("before: app: rows public.t 10, after: app: rows public.t 9");
    expect(inventoryDifference(before, "database app UTF8 C\napp: rows public.t 10")).toBe("before: app: sequence public.s 4true");
    expect(inventoryDifference("", "app: rows public.t 1")).toBe("after: app: rows public.t 1");
  });

  it("names the setting that runs an image again", () => {
    expect(versionOfImage("postgres:17-alpine")).toEqual({ version: "17-alpine", image: null });
    expect(versionOfImage("postgres:14-alpine")).toEqual({ image: "postgres:14-alpine" });
    expect(versionOfImage("pgvector/pgvector:pg17")).toEqual({ image: "pgvector/pgvector:pg17" });
    expect(versionOfImage("registry.local:5000/postgres")).toEqual({ image: "registry.local:5000/postgres" });
  });
});
