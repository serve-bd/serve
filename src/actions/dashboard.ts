import { type ActionResult, callAction } from "@/lib/call-action";

/** Save the signed-in member's overview layout for this organization. */
export const saveDashboard = (input: unknown) => callAction<ActionResult>("dashboard/saveDashboard", [input]);

/** Go back to the default overview. */
export const resetDashboard = () => callAction<ActionResult>("dashboard/resetDashboard", []);
