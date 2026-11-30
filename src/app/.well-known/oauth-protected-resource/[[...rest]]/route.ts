import { baseUrlFor, protectedResourceMetadata } from "@/server/oauth";

export const dynamic = "force-dynamic";

/** How an app connects to the MCP server (RFC 9728). Also at /.well-known/oauth-protected-resource/api/mcp. */
export async function GET(request: Request) {
  return Response.json(protectedResourceMetadata(await baseUrlFor(request)), { headers: { "access-control-allow-origin": "*" } });
}
