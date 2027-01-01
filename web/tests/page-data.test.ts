import { readFileSync } from "node:fs";
import { cache } from "swr/_internal";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { RouteObject } from "react-router";
import type { Early } from "@/lib/page/early";
import { load, loadEarly, opened, outdate } from "@/lib/page/load";

const PAGE = "/api/app/settings/email";
const shown = (url = PAGE) => cache.get(url)?.data;
/** What the server says now. */
let now = "old";
const asked = vi.fn(async () => ({ ok: true, json: async () => now }));
const settle = () => vi.advanceTimersByTimeAsync(0);

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal("fetch", asked);
  asked.mockClear();
  now = "old";
  outdate(true);
});
afterEach(() => vi.useRealTimers());

test("a page takes what was asked for early, without asking again", async () => {
  loadEarly(PAGE);
  loadEarly(PAGE);
  await settle();
  expect(shown()).toBe("old");
  expect(await load(PAGE)).toBe("old");
  expect(asked).toHaveBeenCalledTimes(1);
  expect(await load(PAGE)).toBe("old");
  expect(asked).toHaveBeenCalledTimes(2);
});

test("early data is not for a page that opens much later", async () => {
  loadEarly(PAGE);
  await vi.advanceTimersByTimeAsync(2900);
  expect(shown()).toBe("old");
  await vi.advanceTimersByTimeAsync(101);
  expect(shown()).toBeUndefined();
  now = "new";
  expect(await load(PAGE)).toBe("new");
});

test("a change makes early data wrong, also what is still on its way", async () => {
  loadEarly(PAGE);
  await settle();
  outdate();
  expect(shown()).toBeUndefined();
  loadEarly(PAGE);
  outdate();
  await settle();
  expect(shown()).toBeUndefined();
  now = "new";
  expect(await load(PAGE)).toBe("new");
});

test("a form never opens with old data, a list may, until the person changes something", async () => {
  const list = "/api/app/projects";
  const close = [opened(PAGE, false), opened(list, true)];
  cache.set(PAGE, { data: "form" });
  cache.set(list, { data: "list" });
  outdate();
  // Open pages load again by themselves.
  expect([shown(), shown(list)]).toEqual(["form", "list"]);
  for (const c of close) c();
  await settle();
  expect([shown(), shown(list)]).toEqual([undefined, "list"]);
  outdate(true);
  expect(shown(list)).toBeUndefined();
});

test("another page with the same data takes it over", async () => {
  const close = opened(PAGE, false);
  cache.set(PAGE, { data: "form" });
  close();
  const closeNext = opened(PAGE, false);
  await settle();
  expect(shown()).toBe("form");
  closeNext();
  await settle();
  expect(shown()).toBeUndefined();
});

test("errors wait until the page opens", async () => {
  asked.mockRejectedValueOnce(new Error("offline"));
  loadEarly(PAGE);
  await settle();
  expect(shown()).toBeUndefined();
  expect(await load(PAGE)).toBe("old");
});

test("the routes know the address of each page's data", async () => {
  vi.useRealTimers();
  const { pageData } = await import("../scripts/answers");
  const { routes } = await import("@/routes");
  /** In place of what only an address has. */
  const query = { size: 1, get: () => "*", toString: () => "*" } as unknown as URLSearchParams;
  const part = new Proxy({}, { get: () => "*" }) as Record<string, string>;
  const source = readFileSync(new URL("../src/routes.tsx", import.meta.url), "utf8");
  const files = [...source.matchAll(/(?:path: "([^"]+)",\s*)?\.\.\.page\(\s*\(\) => import\("\.\/(pages\/[^"]+)"\)/g)].map(([, path, file]) => ({ path, file }));
  /** Frames have no path: these come in the order they are written. */
  const frames = files.filter((f) => !f.path);
  let checked = 0;
  const check = (route: RouteObject) => {
    const early = route.handle as Early | undefined;
    const file = early && (route.path ? files.find((f) => f.path === route.path) : frames.shift())?.file;
    route.children?.forEach(check);
    if (!early) return;
    const asks = pageData.get(`${file}.tsx`) ?? (/project\/settings-(?!layout)/.test(file ?? "") ? pageData.get("frames/project-settings.tsx") : undefined);
    // Before sign-in there is no menu whose links could load something early.
    if (file?.startsWith("pages/auth/")) return;
    if (!asks) return expect(early.data, `${file} asks for no data`).toBeUndefined();
    const says = typeof early.data === "function" ? early.data(part, query) : early.data?.replace(/:\w+/g, "*");
    const fits = (address: string) => new RegExp(`^${address.replace(/[.+?^${}()|[\]\\]/g, "\\$&").replaceAll("*", ".*")}$`).test(says ?? "");
    expect(asks.some(fits), `${file} asks for ${asks.join(" or ")}, its route says ${says}`).toBe(true);
    checked++;
  };
  routes.forEach(check);
  expect(checked).toBeGreaterThan(80);
});
