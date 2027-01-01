import { matchRoutes, type RouteObject } from "react-router";
import { isInside } from "@/lib/navigation";
import { loadEarly } from "./load";

/** The address of a page's data, from the parts of its own (already encoded) and its query. */
export type DataOf = string | ((part: Record<string, string>, query: URLSearchParams) => string);

/** What a route says of its page: how to get its code, and where its data is. */
export type Early = { code: () => Promise<unknown>; data?: DataOf };

let routes: RouteObject[] = [];
export const setRoutes = (all: RouteObject[]) => {
  routes = all;
};

const pagesAt = (href: string) =>
  (matchRoutes(routes, new URL(href, "http://here")) ?? []).flatMap(({ route, params }) => {
    const early = route.handle as Early | undefined;
    return early ? [{ early, params }] : [];
  });

/** The addresses of the data a page needs, its frames' too. */
export function dataAt(href: string) {
  const query = new URL(href, "http://here").searchParams;
  return pagesAt(href).flatMap(({ early: { data }, params }) => {
    if (!data) return [];
    const part = Object.fromEntries(Object.entries(params).map(([k, v]) => [k, encodeURIComponent(v ?? "")]));
    return typeof data === "function" ? data(part, query) : data.replace(/:(\w+)/g, (_, name) => part[name]);
  });
}

/** Someone saves data, or has little of it: nothing loads that was not asked for. */
const sparing = () => {
  const line = (navigator as { connection?: { saveData?: boolean; effectiveType?: string } }).connection;
  return !!line?.saveData || /2g$/.test(line?.effectiveType ?? "");
};

/** A page's file is gone after an update: the new release has other names. Once, so a real failure shows. */
export function reloadOnce(error: unknown): Promise<never> {
  const last = Number(sessionStorage.getItem("serve-reloaded") ?? 0);
  if (Date.now() - last < 30_000) throw error;
  sessionStorage.setItem("serve-reloaded", String(Date.now()));
  location.reload();
  return new Promise(() => {});
}

let coming = 0;
/** Whether a page's code is on its way that nobody opened yet: when it fails, the person at work is not disturbed. */
export const isEarly = () => coming > 0;

async function code(href: string) {
  coming++;
  await Promise.allSettled(pagesAt(href).map((p) => p.early.code()));
  coming--;
}

/** Gets a page ready that may open soon, or that opens now: its code and its data, at the same time. */
export function prepare(href: string, now = false) {
  if (!isInside(href) || (!now && sparing())) return;
  void code(href);
  for (const url of dataAt(href)) loadEarly(url);
}

const waiting = new Set<string>();
/** Gets the code of a page when the browser has nothing else to do. */
export function prepareCode(href: string) {
  if (!isInside(href) || sparing()) return;
  waiting.add(href);
  if (waiting.size > 1) return;
  const idle = window.requestIdleCallback ?? ((run: () => void) => setTimeout(run, 500));
  const next = async () => {
    const some = [...waiting].slice(0, 6);
    await Promise.all(some.map(code));
    for (const href of some) waiting.delete(href);
    if (waiting.size) idle(next);
  };
  idle(next);
}
