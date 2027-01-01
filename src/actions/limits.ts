import { type ActionResult, callAction } from "@/lib/call-action";
import type { OrgLimits } from "@/lib/limits";

/** Set an organization's own limits, or pass null to follow the instance defaults again. */
export const saveOrgLimits = (organizationId: string, limits: OrgLimits | null) => callAction<ActionResult>("limits/saveOrgLimits", [organizationId, limits]);

/** Limits for every organization without its own. */
export const saveDefaultOrgLimits = (limits: OrgLimits) => callAction<ActionResult>("limits/saveDefaultOrgLimits", [limits]);
