import { NextResponse, type NextRequest } from "next/server";
import { requireOrg } from "@/server/auth";
import { scanView } from "@/server/images/scan";
import { serviceInOrg } from "@/server/services/access";

/** The last security scan of the images a service runs. */
export async function GET(_request: NextRequest, ctx: RouteContext<"/api/services/[serviceId]/scan">) {
  const { serviceId } = await ctx.params;
  const org = await requireOrg();
  try {
    await serviceInOrg(serviceId, org.org.id);
  } catch {
    return NextResponse.json({ error: "Not found" }, { status: 404 });
  }
  return NextResponse.json(await scanView(serviceId));
}
