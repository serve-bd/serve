import { registerClient } from "@/server/oauth";
import { readBodyLimited } from "@/server/http-body";

export const dynamic = "force-dynamic";

const CORS = { "access-control-allow-origin": "*", "access-control-allow-headers": "content-type", "access-control-allow-methods": "POST" };
/** Registrations per address and hour; registerClient also caps apps that never connect, for all addresses. */
const PER_HOUR = 30;
const recent = new Map<string, number[]>();

/** Dynamic client registration (RFC 7591) for apps that connect to the MCP server. */
export async function POST(request: Request) {
  const { dashboardVisitorIp } = await import("@/server/proxy/trusted-proxies");
  const ip = (await dashboardVisitorIp(request.headers)) ?? "unknown";
  const now = Date.now();
  for (const [key, list] of recent) if (list.every((t) => now - t >= 3_600_000)) recent.delete(key);
  const times = (recent.get(ip) ?? []).filter((t) => now - t < 3_600_000);
  if (times.length >= PER_HOUR) return Response.json({ error: "too_many_requests", error_description: "Too many registrations. Try again later." }, { status: 429, headers: CORS });
  recent.set(ip, [...times, now]);
  const text = await readBodyLimited(request, 64 * 1024);
  let body: unknown = null;
  try {
    body = text ? JSON.parse(text) : null;
  } catch {
    // Answered as invalid metadata below.
  }
  const { status, body: answer } = await registerClient(body);
  return Response.json(answer, { status, headers: { ...CORS, "cache-control": "no-store" } });
}

export async function OPTIONS() {
  return new Response(null, { status: 204, headers: CORS });
}
