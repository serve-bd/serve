import { expect, it } from "vitest";
import { actions, check, pages, problems, type Shape, unread } from "../scripts/answers";

const object = (has: Record<string, { shape: Shape; optional?: boolean }>): Shape => ({
  is: "object",
  has: Object.fromEntries(Object.entries(has).map(([k, v]) => [k, { shape: () => v.shape, optional: !!v.optional }])),
});

it("says what does not fit, and where", () => {
  const service = object({
    name: { shape: { is: "string" } },
    status: {
      shape: {
        is: "one of",
        of: [
          { is: "value", value: "running" },
          { is: "value", value: "stopped" },
        ],
      },
    },
    note: { shape: { is: "string" }, optional: true },
    ports: { shape: { is: "list", of: { is: "number" } } },
  });
  expect(problems(service, { name: "web", status: "running", ports: [80], more: 1 })).toEqual([]);
  expect(problems(service, { status: "broken", ports: [80, "443"], note: null })).toEqual([
    ".name is missing",
    '.status is "broken", and has to be one of "running", "stopped"',
    ".note is null, and may only be left out",
    '.ports[] is "443", and has to be a number',
  ]);
  expect(problems({ is: "one of", of: [service, { is: "null" }] }, null)).toEqual([]);
  // Of two objects, the one that is meant is the one that fits best.
  expect(
    problems({ is: "one of", of: [object({ a: { shape: { is: "string" } }, b: { shape: { is: "string" } } }), service] }, { name: "web", status: "running", ports: null }),
  ).toEqual([".ports is null, and has to be a list"]);
});

it("reads the addresses and types of the dashboard", () => {
  expect(pages.length).toBeGreaterThan(100);
  expect(actions.size).toBeGreaterThan(300);
  // Only the helpers that get their address from a caller.
  expect(unread.map((u) => u.split(":")[0]).sort()).toEqual([
    "components/files/file-manager.tsx",
    "components/files/file-manager.tsx",
    "lib/page/use-page.tsx",
    "lib/page/use-page.tsx",
  ]);
  expect(check("/api/app/me", { name: "Ann", email: 1 })).toEqual([".email is 1, and has to be a string"]);
  expect(check("/api/app/projects", { projects: [], canCreate: true })).toEqual([]);
  expect(check("/api/nothing", {})).toBeUndefined();
});
