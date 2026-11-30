import { exchangeCode } from "@/server/oauth";
import { readBodyLimited } from "@/server/http-body";

export const dynamic = "force-dynamic";

const CORS = { "access-control-allow-origin": "*", "access-control-allow-headers": "content-type, authorization", "access-control-allow-methods": "POST" };

/** The OAuth token endpoint: an approved code and its PKCE verifier become an API token. */
export async function POST(request: Request) {
  const text = (await readBodyLimited(request, 16 * 1024)) ?? "";
  let form: Record<string, string> = {};
  if (request.headers.get("content-type")?.includes("application/json")) {
    try {
      form = Object.fromEntries(Object.entries(JSON.parse(text) as Record<string, unknown>).map(([k, v]) => [k, String(v)]));
    } catch {
      form = {};
    }
  } else form = Object.fromEntries(new URLSearchParams(text));
  const { status, body } = await exchangeCode(form);
  return Response.json(body, { status, headers: { ...CORS, "cache-control": "no-store", pragma: "no-cache" } });
}

export async function OPTIONS() {
  return new Response(null, { status: 204, headers: CORS });
}
