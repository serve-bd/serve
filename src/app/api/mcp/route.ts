import { authenticateToken } from "@/server/api-auth";
import { readBodyLimited } from "@/server/http-body";

export const dynamic = "force-dynamic";

const json = (status: number, body: unknown, headers: Record<string, string> = {}) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json", ...headers } });

/** One JSON-RPC message (or a batch) per POST, answered with JSON: no sessions, no streams. */
export async function POST(request: Request) {
  const { getSettings } = await import("@/server/settings");
  if (!(await getSettings()).apiEnabled) return json(503, { error: "The API is turned off. An admin of this Serve instance can turn it on in Settings → Security." });
  const { auth, error } = await authenticateToken(request);
  if (error) {
    // Points apps at OAuth: they connect with a "Connect" button instead of a pasted token.
    const { baseUrlFor, resourceChallenge } = await import("@/server/oauth");
    error.headers.set("www-authenticate", resourceChallenge(await baseUrlFor(request)));
    return error;
  }
  const text = await readBodyLimited(request, 1024 * 1024);
  if (text === null) return json(413, { error: "The request body is too large." });
  let body: unknown;
  try {
    body = JSON.parse(text);
  } catch {
    return json(400, { jsonrpc: "2.0", id: null, error: { code: -32700, message: "Not valid JSON." } });
  }
  const { handleMessage } = await import("@/server/mcp");
  const { currentVersion } = await import("@/server/instance/version");
  const { baseUrlFor } = await import("@/server/oauth");
  const ctx = { version: currentVersion(), tokenId: auth.tokenId, baseUrl: await baseUrlFor(request) };
  const messages = Array.isArray(body) ? body : [body];
  const answers = (await Promise.all(messages.map((m) => handleMessage(request, m, ctx)))).filter((a) => a !== null);
  // Only notifications: accepted, nothing to answer.
  if (!answers.length) return new Response(null, { status: 202 });
  return json(200, Array.isArray(body) ? answers : answers[0]);
}

/** No stream of server messages: this server only answers. */
export async function GET() {
  return json(405, { error: "Send JSON-RPC messages with POST." }, { allow: "POST" });
}

export const DELETE = GET;
