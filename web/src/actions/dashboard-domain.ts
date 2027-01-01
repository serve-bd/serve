import { type ActionResult, callAction } from "@/lib/call-action";
import type { ConnectionReport } from "@/lib/api-types";

/** Walks the whole path of a dashboard request, from DNS to the Serve process. */
export const checkDashboardConnection = () => callAction<ActionResult<ConnectionReport>>("dashboard-domain/checkDashboardConnection", []);

/** One-click fixes offered by the connection checklist. */
export const fixDashboardConnection = (action: "proxy" | "dns" | "ingress") => callAction<ActionResult>("dashboard-domain/fixDashboardConnection", [action]);
