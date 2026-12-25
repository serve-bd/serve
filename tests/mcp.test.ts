import { beforeEach, describe, expect, it, vi } from "vitest";
import { z } from "zod";

const calls: { url: string; method: string; auth: string | null; body: string | null }[] = [];

vi.mock("@/server/mcp-links", () => ({ signLink: (t: string, m: string, p: string, q: string) => ({ code: `${t}|${m}|${p}|${q}`, expiresAt: new Date(0) }) }));

vi.mock("@/server/api", () => ({
  apiRoutes: [
    { method: "GET", path: "/services/{serviceId}/domains", tag: "Domains", summary: "List domains of a service", needs: ["projects.view"] },
    { method: "POST", path: "/services/{serviceId}/domains", tag: "Domains", summary: "Add a domain", needs: ["domains.manage"], body: z.object({ hostname: z.string() }) },
    { method: "POST", path: "/services/{serviceId}/backups", tag: "Backups", summary: "Back up now", needs: ["backups.manage"] },
    { method: "POST", path: "/services/{serviceId}/deploy/upload", tag: "Deployments", summary: "Deploy uploaded files", needs: ["services.deploy"], consumes: "application/gzip" },
    {
      method: "GET",
      path: "/services/{serviceId}/terminal/{sessionId}",
      tag: "Console",
      summary: "Output of an open shell",
      needs: ["console.access"],
      produces: "text/event-stream",
    },
    { method: "GET", path: "/big", tag: "Misc", summary: "Big", needs: [] },
  ],
  jsonSchema: (s: z.ZodType) => z.toJSONSchema(s),
  handleApi: async (request: Request) => {
    calls.push({ url: request.url, method: request.method, auth: request.headers.get("authorization"), body: request.body ? await request.text() : null });
    if (request.url.includes("/missing")) return Response.json({ error: "Not found" }, { status: 404 });
    if (request.url.includes("/big")) return new Response("x".repeat(150_000));
    if (request.url.includes("/terminal/")) {
      // A stream that never ends on its own.
      const body = new ReadableStream({ start: (c) => c.enqueue(new TextEncoder().encode("data: hello\n\n")) });
      return new Response(body, { headers: { "content-type": "text/event-stream" } });
    }
    return Response.json({ ok: true });
  },
}));

const { handleMessage, toolList } = await import("@/server/mcp");

const request = new Request("https://serve.example.com/api/mcp", {
  method: "POST",
  headers: { authorization: "Bearer srv_test", "content-type": "application/json", "mcp-session-id": "x" },
});
const ctx = { version: "0.6.11", tokenId: "tok1", baseUrl: "https://serve.example.com" };
const rpc = (method: string, params?: Record<string, unknown>) => handleMessage(request, { jsonrpc: "2.0", id: 1, method, params }, ctx);
const call = async (name: string, args: Record<string, unknown>) =>
  (await rpc("tools/call", { name, arguments: args }))?.result as { content: { text: string }[]; isError?: boolean };

describe("MCP server", () => {
  beforeEach(() => {
    calls.length = 0;
  });

  it("agrees on a protocol version the client knows", async () => {
    expect((await rpc("initialize", { protocolVersion: "2025-03-26" }))?.result).toMatchObject({ protocolVersion: "2025-03-26", serverInfo: { name: "serve", version: "0.6.11" } });
    expect((await rpc("initialize", { protocolVersion: "1999-01-01" }))?.result).toMatchObject({ protocolVersion: "2025-06-18" });
  });

  it("runs a command with an answer in one piece and a time limit", async () => {
    await call("run_command", { serviceId: "s1", command: "ls" });
    expect(calls[0]).toMatchObject({ method: "POST", url: "https://serve.example.com/api/v1/services/s1/exec" });
    expect(JSON.parse(calls[0].body!)).toEqual({ command: "ls", timeoutSeconds: 50, json: true });
    expect(toolList().find((t) => t.name === "run_command")?.annotations).toMatchObject({ destructiveHint: true });
  });

  it("answers no notification and refuses what is not JSON-RPC", async () => {
    expect(await handleMessage(request, { jsonrpc: "2.0", method: "notifications/initialized" }, ctx)).toBeNull();
    expect(await handleMessage(request, { id: 1, method: "ping" }, ctx)).toMatchObject({ error: { code: -32600 } });
    expect(await rpc("resources/list")).toMatchObject({ error: { code: -32601 } });
  });

  it("lists tools with schemas, and marks which ones change things", () => {
    const tools = toolList();
    expect(tools.map((t) => t.name)).toContain("call_api");
    for (const t of tools) expect(t.inputSchema).toMatchObject({ type: "object" });
    expect(tools.find((t) => t.name === "list_services")?.annotations.readOnlyHint).toBe(true);
    expect(tools.find((t) => t.name === "call_api")?.annotations.destructiveHint).toBe(true);
  });

  it("calls the API as the caller, with ids kept inside their path segment", async () => {
    await call("deploy_service", { serviceId: "a/../b" });
    expect(calls[0]).toMatchObject({ url: "https://serve.example.com/api/v1/services/a%2F..%2Fb/deploy", method: "POST", auth: "Bearer srv_test", body: "{}" });
    await call("service_logs", { serviceId: "s1", tail: 50 });
    expect(calls[1].url).toBe("https://serve.example.com/api/v1/services/s1/logs?tail=50");
    expect(calls[1].body).toBeNull();
  });

  it("takes API paths as the docs write them", async () => {
    await call("call_api", { method: "POST", path: "/api/v1/services/s1/domains", body: { hostname: "a.example.com" } });
    await call("call_api", { method: "GET", path: "services/s1/domains", query: { limit: 5 } });
    expect(calls.map((c) => c.url)).toEqual(["https://serve.example.com/api/v1/services/s1/domains", "https://serve.example.com/api/v1/services/s1/domains?limit=5"]);
    expect(calls[0].body).toBe('{"hostname":"a.example.com"}');
  });

  it("reports API errors and bad arguments as tool errors", async () => {
    expect(await call("get_service", { serviceId: "missing" })).toMatchObject({ isError: true, content: [{ text: 'HTTP 404: {"error":"Not found"}' }] });
    expect(await call("control_service", { serviceId: "s1", action: "explode" })).toMatchObject({ isError: true });
    expect(calls).toHaveLength(1);
    expect(await rpc("tools/call", { name: "nope" })).toMatchObject({ error: { code: -32602 } });
  });

  it("finds operations by words, best match first, with their schemas", async () => {
    const found = JSON.parse((await call("search_api", { query: "add domain" })).content[0].text);
    expect(found[0]).toMatchObject({ method: "POST", path: "/services/{serviceId}/domains", needs: ["domains.manage"], body: { type: "object" } });
    expect((await call("search_api", {})).content[0].text).toContain("- Domains (2)");
    expect((await call("search_api", { query: "kubernetes" })).content[0].text).toMatch(/^No operation matches/);
  });

  it("gives a one-time link for files, and keeps call_api off them", async () => {
    const link = JSON.parse((await call("file_link", { method: "POST", path: "/services/s1/deploy/upload", query: { message: "hi" } })).content[0].text);
    expect(link.url).toBe("https://serve.example.com/api/mcp/link/tok1|POST|/services/s1/deploy/upload|message=hi");
    expect(link.deployFolder).toContain("tar -czf -");
    expect((await call("file_link", { method: "POST", path: "/nope" })).content[0].text).toMatch(/^No API operation/);
    expect(await call("call_api", { method: "POST", path: "/services/s1/deploy/upload" })).toMatchObject({ isError: true });
    // Slashes around the path do not get it past the check.
    for (const path of ["/services/s1/deploy/upload/", "//services/s1/deploy/upload", "/api/v1//services/s1/deploy/upload/"])
      expect(await call("call_api", { method: "POST", path })).toMatchObject({ isError: true });
    expect(calls).toHaveLength(0);
  });

  it("reads a long GET answer on from an offset", async () => {
    const first = (await call("call_api", { method: "GET", path: "/big" })).content[0].text;
    expect(first).toContain("Call again with offset 100000");
    const rest = (await call("call_api", { method: "GET", path: "/big", offset: 100_000 })).content[0].text;
    expect(rest).toBe("x".repeat(50_000));
  });

  it("answers from a live stream instead of waiting for its end", async () => {
    const out = (await call("call_api", { method: "GET", path: "/services/s1/terminal/t1" })).content[0].text;
    expect(out).toContain("data: hello");
    expect(out).toContain("read for 3 seconds");
  }, 10_000);
});
