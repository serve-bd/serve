import { takeLink } from "@/server/mcp-links";

export const dynamic = "force-dynamic";

/** Runs the one API request a file_link signed: an upload or a download, with curl. */
async function handle(request: Request, { params }: { params: Promise<{ code: string }> }) {
  const link = takeLink((await params).code, request.method);
  if (!link) return Response.json({ error: "This link is invalid, used or expired. Ask for a new one with file_link." }, { status: 410 });
  const { handleApi } = await import("@/server/api");
  const url = new URL(`/api/v1${link.p}${link.q ? `?${link.q}` : ""}`, request.url);
  const headers = new Headers(request.headers);
  headers.delete("authorization");
  headers.delete("cookie");
  const hasBody = request.method !== "GET" && request.method !== "HEAD";
  const forwarded = new Request(url, { method: request.method, headers, body: hasBody ? request.body : undefined, ...(hasBody ? { duplex: "half" } : {}) } as RequestInit);
  return handleApi(forwarded, link.p, { tokenId: link.t });
}

export { handle as GET, handle as POST, handle as PUT, handle as PATCH, handle as DELETE };
