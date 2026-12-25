import { NextResponse, type NextRequest } from "next/server";
import { cannotMessage } from "@/lib/permissions";
import { requireOrg } from "@/server/auth";
import { serviceInOrg } from "@/server/services/access";
import { listRemoved, removedLogs } from "@/server/services/removed-containers";

/** The removed containers of a service, or with ?id= the kept log of one. */
export async function GET(request: NextRequest, ctx: RouteContext<"/api/services/[serviceId]/removed-containers">) {
  const { serviceId } = await ctx.params;
  const org = await requireOrg();
  if (!org.can("logs.view")) return NextResponse.json({ error: cannotMessage("logs.view") }, { status: 403 });
  try {
    await serviceInOrg(serviceId, org.org.id);
  } catch {
    return NextResponse.json({ error: "Not found" }, { status: 404 });
  }
  const id = request.nextUrl.searchParams.get("id");
  if (!id) return NextResponse.json({ containers: await listRemoved(serviceId) });
  const logs = await removedLogs(serviceId, id);
  if (logs === null) return NextResponse.json({ error: "These logs are no longer kept." }, { status: 404 });
  return NextResponse.json({ logs });
}
