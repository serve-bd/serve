import { authorizationServerMetadata, baseUrlFor } from "@/server/oauth";

export const dynamic = "force-dynamic";

/** Serve's OAuth endpoints (RFC 8414), for apps that connect to the MCP server. */
export async function GET(request: Request) {
  return Response.json(authorizationServerMetadata(await baseUrlFor(request)), { headers: { "access-control-allow-origin": "*" } });
}
