import { describe, expect, it, vi } from "vitest";
import { namesStillUsed } from "@/server/databases/old-names";

vi.mock("@/server/db", () => ({ db: {}, schema: {} }));

const app = (name: string, ...env: string[]) => ({ name, env });

describe("old database names", () => {
  it("keeps a dropped name while a running app still has it", () => {
    const apps = [app("bot", "DATABASE_URL=postgres://u:p@old-pg:5432/app"), app("web", "DATABASE_URL=postgres://u:p@pg-abc:5432/app"), app("job", "DB_HOST=old-pg")];
    expect(namesStillUsed(["pg-abc", "old-pg"], ["pg-abc", "new-pg"], apps)).toEqual([{ name: "old-pg", users: ["bot", "job"] }]);
  });
  it("drops a name nobody uses, and is not fooled by a longer name or a variable's own name", () => {
    expect(namesStillUsed(["old-pg"], ["pg-abc"], [app("bot", "H=old-pg-2"), app("web", "H=my-old-pg"), app("x", "old-pg=1")])).toEqual([]);
  });
  it("has nothing to do when the names are the same", () => {
    expect(namesStillUsed(["pg-abc"], ["pg-abc"], [app("bot", "H=pg-abc")])).toEqual([]);
  });
});
