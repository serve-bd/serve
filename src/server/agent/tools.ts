import { and, eq } from "drizzle-orm";
import type { AiMode, AiPreview, AiToolCallPart } from "@/lib/ai";
import type { ApiAuth } from "@/server/api-auth";
import type { ApiRoute } from "@/server/api/router";
import { db, schema } from "@/server/db";
import { type ApiCall, callApi, routeFor, searchApi } from "@/server/mcp";
import { isDangerous, needsPassword, policyOf } from "./policy";
import { BROKEN_INPUT } from "./providers/types";
import { AGENT_TOOLS } from "./prompt";
import { organizationRedactor } from "./secrets";

/** One tool answer sent to the AI. Longer ones lose their middle: the start and the end of a log say the most. */
const MAX_OUTPUT = 40_000;

export type Resolved =
  /** Answered without the API, or refused: the AI gets this text. */
  { kind: "text"; ok: boolean; text: () => Promise<string>; title: string } | { kind: "read" | "ask"; call: ApiCall; route: ApiRoute };

const refuse = (title: string, text: string): Resolved => ({ kind: "text", ok: false, text: async () => text, title });

/**
 * What a tool call really does, from its stored arguments: the same function decides, writes the
 * card and runs it, so what the person allowed is what runs.
 */
export async function resolve(part: Pick<AiToolCallPart, "name" | "input">, auth: ApiAuth): Promise<Resolved> {
  const tool = AGENT_TOOLS.find((t) => t.name === part.name);
  if (!tool) return refuse(`Unknown tool ${part.name.slice(0, 60)}`, `There is no tool ${part.name}.`);
  if (BROKEN_INPUT in part.input) return refuse(tool.title, JSON.stringify({ INVALID_JSON: part.input[BROKEN_INPUT] }));
  const parsed = tool.input.safeParse(part.input);
  if (!parsed.success) {
    const issue = parsed.error.issues[0];
    return refuse(tool.title, `Invalid arguments: ${issue?.path.join(".") || "input"}: ${issue?.message}`);
  }
  const args = parsed.data as Record<string, unknown>;
  const { apiRoutes } = await import("@/server/api");
  if (tool.name === "search_api") {
    // Only operations it could ever run, for this role.
    const offer = (r: ApiRoute) => policyOf(r) !== "deny" && r.needs.every((n) => (n === "admin" || n === "instance" ? auth.admin : auth.can(n)));
    return {
      kind: "text",
      ok: true,
      title: args.query ? `Looked up how to: ${String(args.query).slice(0, 80)}` : "Looked up what is possible",
      text: () => searchApi(String(args.query ?? ""), offer),
    };
  }
  const call = tidy((await tool.run(args, { version: "", tokenId: auth.tokenId, baseUrl: "" })) as ApiCall);
  const route = routeFor(apiRoutes, call.method, call.path);
  if (!route) return refuse(`${call.method} ${call.path}`.slice(0, 200), `There is no operation ${call.method} ${call.path}. Find it with search_api.`);
  const policy = policyOf(route);
  if (policy === "deny") return refuse(route.summary, "The agent may never do this. The person can do it in the dashboard.");
  return { kind: policy, call, route };
}

/** Small mistakes AIs make: a query inside the path, a JSON body written as text. */
function tidy(call: ApiCall): ApiCall {
  const at = call.path.indexOf("?");
  const path = at < 0 ? call.path : call.path.slice(0, at);
  const query = at < 0 ? call.query : { ...Object.fromEntries(new URLSearchParams(call.path.slice(at + 1))), ...call.query };
  let body = call.body;
  if (typeof body === "string") {
    try {
      body = JSON.parse(body);
    } catch {
      // The API says what is wrong with it.
    }
  }
  return { ...call, path, query, body };
}

type Leaf = { key: string; value: string };

/** Every value of a body with its path, nothing left out: the person decides on this list. */
function leaves(value: unknown, key = ""): Leaf[] {
  if (value === undefined) return [];
  if (value && typeof value === "object") {
    const entries = Object.entries(value);
    if (entries.length) return entries.flatMap(([k, v]) => leaves(v, key ? `${key}.${k}` : k));
    return [{ key, value: Array.isArray(value) ? "(empty list)" : "(empty)" }];
  }
  return [{ key, value: value === "" || value === null ? "(empty)" : visible(String(value)) }];
}

/** Characters that hide or turn text around on screen are written out: a card must show what runs. */
const visible = (s: string) => s.replace(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/gu, (c) => (c === "\n" || c === "\t" ? c : `\\u${c.codePointAt(0)!.toString(16).padStart(4, "0")}`));

/** "bot in Slash Commands": only things this person may see. */
async function targetOf(path: string, route: ApiRoute, auth: ApiAuth): Promise<string | null> {
  const names = [...route.path.matchAll(/\{(\w+)\}/g)].map((m) => m[1]);
  const values = new RegExp(`^${route.path.replace(/\{\w+\}/g, "([^/]+)")}/?$`).exec(path)?.slice(1) ?? [];
  const ids = Object.fromEntries(names.map((n, i) => [n, safeDecode(values[i] ?? "")]));
  const inOrg = eq(schema.project.organizationId, auth.organizationId);
  const seen = (projectId: string | undefined) => !!projectId && auth.canAccessProject(projectId);
  const service = async (serviceId: string) => {
    const [s] = await db
      .select({ name: schema.service.name, projectId: schema.project.id, project: schema.project.name })
      .from(schema.service)
      .innerJoin(schema.project, eq(schema.service.projectId, schema.project.id))
      .where(and(eq(schema.service.id, serviceId), inOrg));
    return seen(s?.projectId) ? `${s.name} in ${s.project}` : null;
  };
  let target: string | null = null;
  if (ids.serviceId) target = await service(ids.serviceId);
  else if (ids.deploymentId) {
    const [d] = await db.select({ serviceId: schema.deployment.serviceId }).from(schema.deployment).where(eq(schema.deployment.id, ids.deploymentId));
    target = d ? await service(d.serviceId) : null;
  } else if (ids.backupId) {
    const [b] = await db.select({ serviceId: schema.backup.serviceId }).from(schema.backup).where(eq(schema.backup.id, ids.backupId));
    target = b ? await service(b.serviceId) : null;
  } else if (ids.taskId) {
    const [t] = await db.select({ serviceId: schema.scheduledTask.serviceId }).from(schema.scheduledTask).where(eq(schema.scheduledTask.id, ids.taskId));
    target = t ? await service(t.serviceId) : null;
  } else if (ids.environmentId) {
    const [e] = await db
      .select({ name: schema.environment.name, projectId: schema.project.id, project: schema.project.name })
      .from(schema.environment)
      .innerJoin(schema.project, eq(schema.environment.projectId, schema.project.id))
      .where(and(eq(schema.environment.id, ids.environmentId), inOrg));
    target = seen(e?.projectId) ? `${e.name} in ${e.project}` : null;
  } else if (ids.projectId) {
    const [p] = await db
      .select({ id: schema.project.id, name: schema.project.name })
      .from(schema.project)
      .where(and(eq(schema.project.id, ids.projectId), inOrg));
    target = seen(p?.id) ? p.name : null;
  }
  return target && visible(target);
}

const safeDecode = (s: string) => {
  try {
    return decodeURIComponent(s);
  } catch {
    return s;
  }
};

/** The step's line, or the card of a change. Everything on it comes from the request Serve will run. */
export async function previewOf(r: Resolved, auth: ApiAuth, request: Request): Promise<AiPreview> {
  if (r.kind === "text") return { title: visible(r.title), target: null, request: null, danger: false, password: false, lines: [] };
  const { call, route } = r;
  const base = { title: route.summary, target: await targetOf(call.path, route, auth), request: visible(`${call.method} ${call.path}`) };
  if (r.kind === "read") return { ...base, danger: false, password: false, lines: [] };
  const before = await current(call, auth, request);
  const lines = [
    ...leaves(call.query).map((l) => ({ key: l.key, after: l.value })),
    ...leaves(call.body).map((l) => {
      const was = before.get(l.key);
      return { key: visible(l.key), after: l.value, ...(was !== undefined && was !== l.value ? { before: was } : {}) };
    }),
  ];
  return { ...base, danger: isDangerous(route, call.body), password: needsPassword(route), lines };
}

/** The values a change replaces, when the same address can be read: {"service": {"name": …}} as name. */
async function current(call: ApiCall, auth: ApiAuth, request: Request) {
  const out = new Map<string, string>();
  if (call.method !== "PATCH" && call.method !== "PUT") return out;
  const { apiRoutes } = await import("@/server/api");
  const get = routeFor(apiRoutes, "GET", call.path);
  if (!get || policyOf(get) !== "read") return out;
  const res = await callApi(request, { method: "GET", path: call.path }, { auth }).catch(() => null);
  if (!res?.ok) return out;
  try {
    const data = JSON.parse(res.text) as Record<string, unknown>;
    const inner = Object.keys(data).length === 1 ? Object.values(data)[0] : data;
    for (const l of leaves(inner)) out.set(l.key, l.value);
  } catch {
    // Cut or not JSON: the card shows the new values only.
  }
  return out;
}

export function shorten(text: string, max = MAX_OUTPUT) {
  if (text.length <= max) return text;
  const half = Math.floor(max / 2);
  return `${text.slice(0, half)}\n… (${text.length - 2 * half} characters left out here: ask for less, like a smaller tail) …\n${text.slice(-half)}`;
}

/** How long a repeated look at a deploy waits for its end. Then the AI looks again: its role is checked at every step. */
const FOLLOW_MS = 120_000;

/** A deploy that still runs, from the start of its answer. Text inside a log has its quotes escaped. One that waits for approval needs a person. */
const deploying = (r: Resolved, text: string) =>
  r.kind === "read" && r.route.path.startsWith("/deployments/{deploymentId}") && /^(queued|building|deploying)$/.test(/(?<!\\)"status":\s*"(\w+)"/.exec(text)?.[1] ?? "");

/** Runs it. `allowed`: the person pressed Allow for exactly this call; without it only look-ups run. `again`: this run made the same look-up before, so one at a running deploy answers when it ends. */
export async function runTool(
  r: Resolved,
  o: { auth: ApiAuth; request: Request; mode: AiMode; allowed: boolean; confirmed?: boolean; again?: boolean; everyMs?: number },
): Promise<{ ok: boolean; output: string }> {
  if (r.kind === "text") return { ok: r.ok, output: shorten(await r.text()) };
  if (r.kind === "ask" && !o.allowed) return { ok: false, output: "This did not run: the person has not allowed it." };
  const call = () =>
    callApi(o.request, r.call, {
      auth: { ...o.auth, deleteProof: !!o.confirmed },
      // After the call, so a password it just made is known too.
      clean: async (text) => (await organizationRedactor(o.auth.organizationId))(text),
    });
  let res = await call();
  for (const end = Date.now() + FOLLOW_MS; o.again && res.ok && deploying(r, res.text) && Date.now() < end && !o.request.signal.aborted; ) {
    await new Promise((done) => setTimeout(done, o.everyMs ?? 2000));
    if (!o.request.signal.aborted) res = await call();
  }
  return { ok: res.ok, output: shorten(res.text.replaceAll("This token", "This person's role").replace(/ A token never has more than its owner's role allows\./, "")) };
}
