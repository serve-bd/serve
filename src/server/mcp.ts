import { z } from "zod";
import type { ApiAuth } from "@/server/api-auth";
import type { ApiRoute, Method } from "@/server/api/router";

/*
 * The MCP server (/api/mcp): AI tools such as Claude Code and Cursor run Serve through the REST
 * API. Streamable HTTP without sessions or streams: each POST is one JSON-RPC message answered
 * with JSON. Every tool call goes through /api/v1 with the caller's own token, so permissions,
 * project limits, rate limits and the activity log apply exactly as for any API client.
 */

const PROTOCOL_VERSIONS = ["2025-06-18", "2025-03-26", "2024-11-05"];
/** A tool answer longer than this is cut: logs can be long, and the AI reads every character. */
const MAX_TEXT = 100_000;

export type ApiCall = { method: Method; path: string; query?: Record<string, unknown>; body?: unknown; offset?: number };
/** Who calls: the token, and the address the AI reached Serve at (for links). */
export type McpContext = { version: string; tokenId: string; baseUrl: string };
type Annotations = { readOnlyHint?: boolean; destructiveHint?: boolean; idempotentHint?: boolean; openWorldHint?: boolean };
type Tool = {
  name: string;
  title: string;
  description: string;
  input: z.ZodObject;
  annotations: Annotations;
  /** The API request the tool makes, or a local answer (search_api). */
  run: (args: Record<string, unknown>, ctx: McpContext) => ApiCall | Promise<{ text: string }>;
};

const id = (what: string) => z.string().min(1).describe(`The ${what}'s id`);
const seg = (v: unknown) => encodeURIComponent(String(v));
const read: Annotations = { readOnlyHint: true, openWorldHint: false };
const methods = z.enum(["GET", "POST", "PUT", "PATCH", "DELETE"]);
/** An API path as the AI may write it: with /api/v1 in front, or without the first slash. */
const apiPath = (p: unknown) =>
  `/${String(p)
    .replace(/^\/*(api\/v1\/?)?/, "")
    .replace(/^\/+|\/+$/g, "")}`;

export const TOOLS: Tool[] = [
  {
    name: "list_projects",
    title: "List projects",
    description: "Projects the token may reach, with their ids.",
    input: z.object({}),
    annotations: read,
    run: () => ({ method: "GET", path: "/projects" }),
  },
  {
    name: "list_services",
    title: "List services",
    description: "Services with their id, type, status, project and environment. Filter by project, environment or type (app, database, compose).",
    input: z.object({
      projectId: z.string().optional(),
      environmentId: z.string().optional(),
      type: z.enum(["app", "database", "compose"]).optional(),
    }),
    annotations: read,
    run: (a) => ({ method: "GET", path: "/services", query: a }),
  },
  {
    name: "get_service",
    title: "Get a service",
    description: "One service: its source, status, domains, resources and current deployment.",
    input: z.object({ serviceId: id("service") }),
    annotations: read,
    run: (a) => ({ method: "GET", path: `/services/${seg(a.serviceId)}` }),
  },
  {
    name: "deploy_service",
    title: "Deploy a service",
    description: "Deploys the latest commit or image. Answers with the deploymentId: follow it with deployment_logs.",
    input: z.object({ serviceId: id("service"), noCache: z.boolean().optional().describe("Build without the build cache") }),
    annotations: { destructiveHint: false, idempotentHint: false, openWorldHint: false },
    run: (a) => ({ method: "POST", path: `/services/${seg(a.serviceId)}/deploy`, body: { noCache: a.noCache } }),
  },
  {
    name: "list_deployments",
    title: "List deployments",
    description: "Deployments of a service, newest first, with status, commit and error.",
    input: z.object({ serviceId: id("service") }),
    annotations: read,
    run: (a) => ({ method: "GET", path: `/services/${seg(a.serviceId)}/deployments` }),
  },
  {
    name: "deployment_logs",
    title: "Deployment logs",
    description:
      "The build and deploy log of a deployment, with its status. To follow one still running, call again with the offset from the previous answer: only newer text comes back.",
    input: z.object({ deploymentId: id("deployment"), offset: z.number().int().min(0).optional() }),
    annotations: read,
    run: (a) => ({ method: "GET", path: `/deployments/${seg(a.deploymentId)}/logs`, query: { offset: a.offset } }),
  },
  {
    name: "service_logs",
    title: "App logs",
    description: "The last lines each running container of a service wrote (tail 10 to 5000, default 200). since (RFC 3339 or Unix seconds) gives only newer lines.",
    input: z.object({ serviceId: id("service"), tail: z.number().int().min(10).max(5000).optional(), since: z.string().optional() }),
    annotations: read,
    run: (a) => ({ method: "GET", path: `/services/${seg(a.serviceId)}/logs`, query: { tail: a.tail, since: a.since } }),
  },
  {
    name: "removed_container_logs",
    title: "Logs of removed containers",
    description:
      "The last lines of containers a deploy replaced, or that failed to start and were removed. Lists them newest first with their exit code, and gives the lines of one: container (an id from the list), or the newest.",
    input: z.object({ serviceId: id("service"), container: z.string().optional(), tail: z.number().int().min(10).max(2000).optional() }),
    annotations: read,
    run: (a) => ({ method: "GET", path: `/services/${seg(a.serviceId)}/logs/removed`, query: { container: a.container, tail: a.tail } }),
  },
  {
    name: "image_scan",
    title: "Security holes in the images",
    description: "Known security holes in the images a service runs, worst first, with the package versions that fix them.",
    input: z.object({ serviceId: id("service") }),
    annotations: read,
    run: (a) => ({ method: "GET", path: `/services/${seg(a.serviceId)}/scan` }),
  },
  {
    name: "run_command",
    title: "Run a command in a service",
    description:
      "Runs a shell command (sh -c) in a running container of a service, waits for it and gives its exit code and the end of its output. For migrations, one-off scripts and looking around. It can change or delete data. Nobody can answer a prompt: pass flags like --yes. The command is stopped at the timeout. target picks one compose service or container; without it the first one runs it.",
    input: z.object({
      serviceId: id("service"),
      command: z.string().min(1).max(4000).describe("Like: npx prisma migrate deploy"),
      target: z.string().optional().describe("A compose service or container name"),
      timeoutSeconds: z.number().int().min(1).max(900).optional().describe("50 when left out. Your own tool may give up after 60 seconds"),
    }),
    annotations: { destructiveHint: true, idempotentHint: false, openWorldHint: true },
    run: (a) => ({
      method: "POST",
      path: `/services/${seg(a.serviceId)}/exec`,
      body: { command: a.command, target: a.target, timeoutSeconds: a.timeoutSeconds ?? 50, json: true },
    }),
  },
  {
    name: "control_service",
    title: "Start, stop or restart a service",
    description: "Stop takes the service offline until it is started again. Its data stays.",
    input: z.object({ serviceId: id("service"), action: z.enum(["start", "stop", "restart"]) }),
    annotations: { destructiveHint: true, idempotentHint: true, openWorldHint: false },
    run: (a) => ({ method: "POST", path: `/services/${seg(a.serviceId)}/${a.action}` }),
  },
  {
    name: "search_api",
    title: "Search the Serve API",
    description:
      "Finds Serve API operations by words (like 'domain', 'backup restore', 'variables'): method, path, what it does, the permissions it needs and its query and body schemas. Use it for anything the other tools do not cover, then run the operation with call_api. Without words, lists the groups.",
    input: z.object({ query: z.string().optional().describe("Words to look for") }),
    annotations: read,
    run: async (a) => ({ text: await searchApi(String(a.query ?? "")) }),
  },
  {
    name: "call_api",
    title: "Call the Serve API",
    description:
      "Runs one Serve API operation, as search_api lists it. path is the operation's path with its {placeholders} filled in, like /services/abc123/domains. It may change or delete things: check with search_api what it does first. Operations that send or return files (uploads, downloads) need file_link instead. A live stream (an open shell's output) is read for a few seconds.",
    input: z.object({
      method: methods,
      path: z.string().min(1).describe("Like /services/abc123/domains"),
      query: z.record(z.string(), z.union([z.string(), z.number(), z.boolean()])).optional(),
      body: z.unknown().optional().describe("The JSON body, for operations that take one"),
      offset: z.number().int().min(0).optional().describe("A GET answer that was cut: where to go on reading, as the cut answer says"),
    }),
    annotations: { destructiveHint: true, openWorldHint: false },
    run: (a) => ({
      method: a.method as Method,
      path: apiPath(a.path),
      query: a.query as Record<string, unknown> | undefined,
      body: a.body,
      offset: a.method === "GET" ? (a.offset as number | undefined) : undefined,
    }),
  },
  {
    name: "file_link",
    title: "Link to send or get a file",
    description:
      "For API operations that take or give a file, which MCP cannot carry: deploying a folder (POST /services/{serviceId}/deploy/upload with a .tar.gz), uploading or downloading files of a service or server, importing or downloading a backup. Answers with a one-time link for that one request, valid 10 minutes, and a curl command to run it: the link carries the permission, so curl needs no token.",
    input: z.object({
      method: methods,
      path: z.string().min(1).describe("The operation's path, placeholders filled in"),
      query: z.record(z.string(), z.union([z.string(), z.number(), z.boolean()])).optional(),
    }),
    annotations: { destructiveHint: true, openWorldHint: false },
    run: async (a, ctx) => ({ text: await fileLink(a.method as Method, apiPath(a.path), (a.query ?? {}) as Record<string, unknown>, ctx) }),
  },
];

/** API operations matching the words, best first; the groups when there are none. `offer`: leaves operations out. */
export async function searchApi(text: string, offer: (r: ApiRoute) => boolean = () => true) {
  const { apiRoutes: all, jsonSchema } = await import("@/server/api");
  const apiRoutes = all.filter(offer);
  const words = text.toLowerCase().split(/\W+/).filter(Boolean);
  if (!words.length) {
    const tags = new Map<string, number>();
    for (const r of apiRoutes) tags.set(r.tag, (tags.get(r.tag) ?? 0) + 1);
    return `Groups (search with one of these words, or any other):\n${[...tags].map(([t, n]) => `- ${t} (${n})`).join("\n")}`;
  }
  const scored = apiRoutes
    .map((r) => {
      const hay = `${r.tag} ${r.path} ${r.summary} ${r.description ?? ""}`.toLowerCase();
      const head = `${r.tag} ${r.path} ${r.summary}`.toLowerCase();
      const score = words.reduce((s, w) => s + (head.includes(w) ? 3 : hay.includes(w) ? 1 : 0), 0);
      return { r, score, all: words.every((w) => hay.includes(w)) };
    })
    .filter((x) => x.score > 0)
    .sort((a, b) => Number(b.all) - Number(a.all) || b.score - a.score)
    .slice(0, 12);
  if (!scored.length) return "No operation matches. Search with other words, or without words to see the groups.";
  return JSON.stringify(
    scored.map(({ r }) => ({
      method: r.method,
      path: r.path,
      summary: r.summary,
      ...(FILE_ROUTE(r) ? { use: "file_link" } : {}),
      ...(r.description ? { description: r.description } : {}),
      needs: r.needs,
      ...(r.query ? { query: jsonSchema(r.query) } : {}),
      ...(r.body ? { body: jsonSchema(r.body) } : {}),
    })),
    null,
    1,
  );
}

/** Operations that take or give a file: a file as the body, or an answer that is not JSON or text. */
export const FILE_ROUTE = (r: { produces?: string; consumes?: string }) => !!r.consumes || (!!r.produces && !/^text\//.test(r.produces));

/** The API operation a request runs, if any. */
export function routeFor<R extends { method: string; path: string }>(routes: R[], method: string, path: string) {
  // As the router matches: surrounding slashes do not count.
  const p = `/${path.replace(/^\/+|\/+$/g, "")}`;
  return routes.find((r) => r.method === method && new RegExp(`^${r.path.replace(/\{\w+\}/g, "[^/]+")}/?$`).test(p));
}

/** A long answer, from `offset`, cut to MAX_TEXT; a GET can be read on from where it was cut. */
export function cut(text: string, offset = 0, readOn = false) {
  const part = text.slice(offset, offset + MAX_TEXT);
  const rest = text.length - offset - part.length;
  if (rest <= 0) return part;
  return `${part}\n… (cut: ${rest} more characters${readOn ? `. Call again with offset ${offset + part.length} to read on` : ""})`;
}

/** A one-time link for a file transfer, with the curl command that runs it. */
async function fileLink(method: Method, path: string, query: Record<string, unknown>, ctx: McpContext) {
  const { apiRoutes } = await import("@/server/api");
  const route = routeFor(apiRoutes, method, path);
  if (!route) return `No API operation ${method} ${path}. Find it with search_api.`;
  const { signLink } = await import("@/server/mcp-links");
  const q = new URLSearchParams(Object.entries(query).map(([k, v]) => [k, String(v)])).toString();
  const { code, expiresAt } = signLink(ctx.tokenId, method, path, q, Date.now());
  const url = `${ctx.baseUrl}/api/mcp/link/${code}`;
  const curl = method === "GET" ? `curl -fL -o <file> '${url}'` : `curl -f -X ${method} -H 'content-type: application/octet-stream' --data-binary @<file> '${url}'`;
  return JSON.stringify(
    {
      url,
      method,
      expiresAt,
      runsOnce: true,
      operation: { summary: route.summary, ...(route.description ? { description: route.description } : {}), needs: route.needs },
      curl,
      ...(path.endsWith("/deploy/upload")
        ? { deployFolder: `tar -czf - -C <folder> --exclude=.git --exclude=node_modules . | curl -f -X POST -H 'content-type: application/gzip' --data-binary @- '${url}'` }
        : {}),
    },
    null,
    1,
  );
}

/**
 * Runs one API request as the caller: the same token, address and client. For the AI agent: `auth`
 * runs it as this member instead, and `clean` takes secrets out of the whole answer before it is cut
 * (a cut through a secret would leave half of it).
 */
export async function callApi(request: Request, call: ApiCall, { auth, clean }: { auth?: ApiAuth; clean?: (text: string) => Promise<string> } = {}) {
  const { handleApi, apiRoutes } = await import("@/server/api");
  const route = routeFor(apiRoutes, call.method, call.path);
  if (route && FILE_ROUTE(route))
    return { ok: false, text: `${call.method} ${call.path} sends or returns a file, which MCP cannot carry: get a link for it with file_link and run it with curl.` };
  const url = new URL(`/api/v1${call.path}`, request.url);
  for (const [k, v] of Object.entries(call.query ?? {})) if (v !== undefined && v !== null && v !== "") url.searchParams.set(k, String(v));
  const headers = new Headers(request.headers);
  for (const h of ["content-length", "content-type", "accept", "mcp-protocol-version", "mcp-session-id"]) headers.delete(h);
  const hasBody = call.method !== "GET" && call.method !== "DELETE";
  if (hasBody) headers.set("content-type", "application/json");
  const res = await handleApi(new Request(url, { method: call.method, headers, body: hasBody ? JSON.stringify(call.body ?? {}) : undefined, signal: request.signal }), call.path, {
    auth,
  });
  const read = res.headers.get("content-type")?.startsWith("text/event-stream") ? await readFor(res, STREAM_MS) : await readCapped(res, MAX_READ);
  const text = clean ? await clean(read) : read;
  const shown = cut(text, call.offset ?? 0, call.method === "GET");
  return { ok: res.ok, text: res.ok ? shown : `HTTP ${res.status}: ${shown}` };
}

/** The most of one answer held in memory: enough to read on with offset, never a whole large file. */
const MAX_READ = 8 * 1024 * 1024;

/** An answer's text, up to `max` bytes: the rest is not read. */
async function readCapped(res: Response, max: number) {
  const reader = res.body?.getReader();
  if (!reader) return "";
  const chunks: Uint8Array[] = [];
  let size = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    chunks.push(value);
    size += value.length;
    if (size >= max) {
      void reader.cancel().catch(() => {});
      return `${new TextDecoder().decode(Buffer.concat(chunks).subarray(0, max))}\n… (the answer is longer than ${max / 1024 / 1024} MB: not read further; for a file, use file_link)`;
    }
  }
  return new TextDecoder().decode(Buffer.concat(chunks));
}

/** How long a live stream (an open shell's output) is read before answering. */
const STREAM_MS = 3000;

/** What a stream sends within `ms`, then it is closed: it would never end on its own. */
async function readFor(res: Response, ms: number) {
  const reader = res.body?.getReader();
  if (!reader) return "";
  const decoder = new TextDecoder();
  let text = "";
  const stop = setTimeout(() => void reader.cancel().catch(() => {}), ms);
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      text += decoder.decode(value, { stream: true });
      if (text.length > MAX_TEXT) break;
    }
  } catch {
    // Cancelled at the deadline.
  } finally {
    clearTimeout(stop);
    void reader.cancel().catch(() => {});
  }
  return `${text}\n(the stream was read for ${ms / 1000} seconds: call again for newer output)`;
}

type RpcMessage = { jsonrpc?: string; id?: string | number | null; method?: string; params?: Record<string, unknown> };
type RpcAnswer = { jsonrpc: "2.0"; id: string | number | null; result?: unknown; error?: { code: number; message: string } };

const answer = (id: RpcMessage["id"], result: unknown): RpcAnswer => ({ jsonrpc: "2.0", id: id ?? null, result });
const fail = (id: RpcMessage["id"], code: number, message: string): RpcAnswer => ({ jsonrpc: "2.0", id: id ?? null, error: { code, message } });

export const toolList = () =>
  TOOLS.map((t) => ({
    name: t.name,
    title: t.title,
    description: t.description,
    inputSchema: z.toJSONSchema(t.input, { io: "input", unrepresentable: "any" }),
    annotations: { title: t.title, ...t.annotations },
  }));

/** One JSON-RPC message; null for a notification (no answer). */
export async function handleMessage(request: Request, msg: RpcMessage, ctx: McpContext): Promise<RpcAnswer | null> {
  if (msg?.jsonrpc !== "2.0" || typeof msg.method !== "string") return fail(msg?.id, -32600, "Not a JSON-RPC 2.0 request.");
  if (msg.id === undefined) return null;
  switch (msg.method) {
    case "initialize": {
      const asked = String(msg.params?.protocolVersion ?? "");
      return answer(msg.id, {
        protocolVersion: PROTOCOL_VERSIONS.includes(asked) ? asked : PROTOCOL_VERSIONS[0],
        capabilities: { tools: { listChanged: false } },
        serverInfo: { name: "serve", title: "Serve", version: ctx.version },
        instructions:
          "Serve deploys apps, databases and Docker Compose stacks on the user's servers. Start with list_projects or list_services to find ids. deploy_service answers with a deploymentId: read deployment_logs until its status is success or failed. For anything else, search_api finds the operation and call_api runs it; operations that send or return files go through file_link and curl. The token's permissions limit every call.",
      });
    }
    case "ping":
      return answer(msg.id, {});
    case "tools/list":
      return answer(msg.id, { tools: toolList() });
    case "tools/call": {
      const tool = TOOLS.find((t) => t.name === msg.params?.name);
      if (!tool) return fail(msg.id, -32602, `No tool ${String(msg.params?.name)}.`);
      const parsed = tool.input.safeParse(msg.params?.arguments ?? {});
      if (!parsed.success) {
        const issue = parsed.error.issues[0];
        return answer(msg.id, { content: [{ type: "text", text: `Invalid arguments: ${issue.path.join(".") || "input"}: ${issue.message}` }], isError: true });
      }
      const call = await tool.run(parsed.data as Record<string, unknown>, ctx);
      if ("text" in call) return answer(msg.id, { content: [{ type: "text", text: cut(call.text) }] });
      const res = await callApi(request, call);
      return answer(msg.id, { content: [{ type: "text", text: res.text }], ...(res.ok ? {} : { isError: true }) });
    }
    default:
      return fail(msg.id, -32601, `No method ${msg.method}.`);
  }
}
