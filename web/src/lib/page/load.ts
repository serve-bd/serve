import { mutate } from "swr";
import { leaveTo } from "@/lib/navigation";

/** The page needs a permission the person's role does not have. */
export class NoPermission extends Error {
  constructor(public permission: string) {
    super("Your role cannot open this page.");
  }
}

/** It does not exist, or the person cannot reach it. */
export class NotFound extends Error {}

/** An answer that sends the browser elsewhere is on its way: the page keeps its loading state. */
const never = () => new Promise<never>(() => {});

type Answer = { ok: true; data: unknown } | { ok: false; status: number; body: { error?: string; redirect?: string; missing?: string[] } };

async function ask(url: string): Promise<Answer> {
  const res = await fetch(url, { headers: { accept: "application/json" } });
  if (res.ok) return { ok: true, data: await res.json() };
  return { ok: false, status: res.status, body: await res.json().catch(() => ({})) };
}

/*
 * SWR keeps data in memory after its page closes. But forms copy it once, when they open: with old data in one, saving
 * would put an old value back, and not every change is told by /api/events. So a page opens with data that was asked for
 * at most FRESH ago, for this opening, and forgets it when it closes.
 * Only pages that just show things ("keep") open with what they showed last, while the new data loads.
 */
const FRESH = 3000;

/** Answers asked for before a page opened. The page takes its own instead of asking again. */
const early = new Map<string, { at: number; answer: Promise<Answer> }>();
/** How many open pages show the data of an address. */
const open = new Map<string, number>();
/** Addresses of data that no page shows, and when it goes away. */
const closing = new Map<string, ReturnType<typeof setTimeout>>();
/** Addresses of pages that open with what they showed last. */
const kept = new Set<string>();

function forget(url: string) {
  clearTimeout(closing.get(url));
  closing.delete(url);
  early.delete(url);
  // Not `revalidate: false`: SWR would hand a request that is under way to the next page, and then drop its answer.
  void mutate(url, undefined);
}

function forgetIn(ms: number, url: string) {
  if (kept.has(url)) return;
  clearTimeout(closing.get(url));
  closing.set(url, setTimeout(forget, ms, url));
}

/**
 * Something changed: what closed pages knew, and what was asked for early, may be wrong now. `all`: the person changed it
 * here, so no page may open with how it was before, not even for a moment.
 */
export function outdate(all = false) {
  early.clear();
  for (const url of [...closing.keys(), ...(all ? kept : [])]) if (!open.has(url)) forget(url);
}

/** A page shows this address until the answer is called. */
export function opened(url: string, keep: boolean) {
  open.set(url, (open.get(url) ?? 0) + 1);
  clearTimeout(closing.get(url));
  closing.delete(url);
  if (keep) kept.add(url);
  return () => {
    const left = (open.get(url) ?? 1) - 1;
    if (left > 0) return void open.set(url, left);
    open.delete(url);
    // Not right now: another page with the same data may open in its place.
    forgetIn(0, url);
  };
}

/** Asks for the data of a page that may open soon. Errors wait until it does. */
export function loadEarly(url: string) {
  const known = early.get(url);
  if (open.has(url) || (known && Date.now() - known.at < FRESH)) return;
  const entry = { at: Date.now(), answer: ask(url) };
  early.set(url, entry);
  entry.answer.then(
    (answer) => {
      // Changed since, or the page opened and took it.
      if (early.get(url) !== entry || !answer.ok || open.has(url)) return;
      void mutate(url, answer.data, { revalidate: false });
      forgetIn(FRESH, url);
    },
    () => early.get(url) === entry && early.delete(url),
  );
}

/** Loads a page's data. Signed out, or a step to do first (setup): the browser goes there instead. */
export async function load<T>(url: string): Promise<T> {
  const entry = early.get(url);
  early.delete(url);
  const answer = await (entry && Date.now() - entry.at < FRESH ? entry.answer.catch(() => ask(url)) : ask(url));
  if (answer.ok) return answer.data as T;
  const { status, body } = answer;
  if (body.redirect) {
    leaveTo(body.redirect);
    return never();
  }
  if (status === 401) {
    const here = window.location.pathname + window.location.search;
    leaveTo(here === "/" ? "/login" : `/login?next=${encodeURIComponent(here)}`);
    return never();
  }
  if (status === 404) throw new NotFound(body.error);
  if (body.missing?.[0]) throw new NoPermission(body.missing[0]);
  throw new Error(body.error ?? `Request failed (${status})`);
}
