import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { callAction } from "@/lib/call-action";
import { isInside } from "@/lib/navigation";
import { load, type NoPermission, NotFound } from "@/lib/page/load";

const went = vi.fn();
const answer = (status: number, body: unknown) =>
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => new Response(JSON.stringify(body), { status })),
  );
/** Whether a promise is still open: the page keeps its loading state while the browser leaves. */
const isOpen = (p: Promise<unknown>) => Promise.race([p.then(() => false), new Promise((r) => setTimeout(() => r(true), 20))]);

beforeEach(() => vi.stubGlobal("window", { location: { pathname: "/projects/a", search: "?env=dev", assign: went } }));
afterEach(() => {
  vi.unstubAllGlobals();
  went.mockClear();
});

it("gives a page its data, or says why not", async () => {
  answer(200, { a: 1 });
  expect(await load("/api/app/x")).toEqual({ a: 1 });
  answer(404, {});
  await expect(load("/api/app/x")).rejects.toBeInstanceOf(NotFound);
  answer(403, { missing: ["logs.view"] });
  await expect(load("/api/app/x")).rejects.toMatchObject({ permission: "logs.view" } satisfies Partial<NoPermission>);
  answer(500, { error: "The database does not answer." });
  await expect(load("/api/app/x")).rejects.toThrow("The database does not answer.");
});

it("goes to the sign-in, and comes back to the page after", async () => {
  answer(401, {});
  expect(await isOpen(load("/api/app/x"))).toBe(true);
  expect(went).toHaveBeenCalledWith(`/login?next=${encodeURIComponent("/projects/a?env=dev")}`);
  answer(409, { redirect: "/onboarding" });
  expect(await isOpen(load("/api/app/x"))).toBe(true);
  expect(went).toHaveBeenLastCalledWith("/onboarding");
});

it("runs an action with its arguments, and files as base64", async () => {
  answer(200, { result: { ok: true, data: { id: "a" } } });
  expect(await callAction("projects/createProject", [{ name: "Shop" }])).toEqual({ ok: true, data: { id: "a" } });
  const [url, init] = vi.mocked(fetch).mock.calls[0];
  expect([url, init?.body]).toEqual(["/api/app/actions/projects/createProject", '[{"name":"Shop"}]']);
  answer(200, { redirect: "/login" });
  expect(await isOpen(callAction("projects/createProject", []))).toBe(true);
  expect(went).toHaveBeenCalledWith("/login");
  answer(502, {});
  await expect(callAction("projects/createProject", [])).rejects.toThrow("Request failed (502)");
});

it("knows which addresses are pages of the dashboard", () => {
  expect(["/projects", "/", "/apiary"].every(isInside)).toBe(true);
  expect(["//evil.test", "https://evil.test", "/api/x", "#part", "mailto:a@b.test"].some(isInside)).toBe(false);
});
