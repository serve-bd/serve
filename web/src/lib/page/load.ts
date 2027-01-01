import { leaveTo } from "@/lib/navigation";

/** An answer that sends the browser elsewhere is on its way: the page keeps its loading state. */
const never = () => new Promise<never>(() => {});

/** Loads a page's data. Signed out, or a step to do first (setup): the browser goes there instead. */
export async function load<T>(url: string): Promise<T> {
  const res = await fetch(url, { headers: { accept: "application/json" } });
  if (res.ok) return res.json();
  const body = (await res.json().catch(() => ({}))) as { error?: string; redirect?: string; missing?: string[] };
  if (body.redirect) {
    leaveTo(body.redirect);
    return never();
  }
  if (res.status === 401) {
    const here = window.location.pathname + window.location.search;
    leaveTo(here === "/" ? "/login" : `/login?next=${encodeURIComponent(here)}`);
    return never();
  }
  if (res.status === 404) throw new NotFound(body.error);
  if (body.missing?.[0]) throw new NoPermission(body.missing[0]);
  throw new Error(body.error ?? `Request failed (${res.status})`);
}

/** The page needs a permission the person's role does not have. */
export class NoPermission extends Error {
  constructor(public permission: string) {
    super("Your role cannot open this page.");
  }
}

/** It does not exist, or the person cannot reach it. */
export class NotFound extends Error {}
