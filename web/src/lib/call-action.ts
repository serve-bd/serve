import { leaveTo } from "./navigation";
import { outdate } from "./page/load";

export type ActionResult<T = null> = { ok: true; data: T } | { ok: false; error: string };

/** A form with files as JSON: its answers by name, a file as { name, type, data } with its bytes in base64. */
async function formValues(form: FormData) {
  const values: Record<string, unknown> = {};
  for (const [name, value] of form) {
    if (typeof value === "string") {
      values[name] = value;
      continue;
    }
    const url = await new Promise<string>((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result));
      reader.onerror = () => reject(reader.error);
      reader.readAsDataURL(value);
    });
    values[name] = { name: value.name, type: value.type, data: url.slice(url.indexOf(",") + 1) };
  }
  return values;
}

/** Does something on the server: "module/name" is one of the actions in src/server/src/actions. */
export async function callAction<T>(name: string, args: unknown[]): Promise<T> {
  const res = await fetch(`/api/app/actions/${name}`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(await Promise.all(args.map((a) => (a instanceof FormData ? formValues(a) : a)))),
  });
  const body = (await res.json().catch(() => ({}))) as { result?: T; error?: string; redirect?: string };
  if (body.redirect) {
    leaveTo(body.redirect);
    return new Promise(() => {});
  }
  if (!res.ok) throw new Error(body.error ?? `Request failed (${res.status})`);
  outdate();
  return body.result as T;
}
