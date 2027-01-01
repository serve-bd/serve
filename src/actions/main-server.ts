import { type ActionResult, callAction } from "@/lib/call-action";
import type { MainServerResult } from "@/lib/api-types";

/**
 * Make one of an app's extra servers its main one: visitors enter through it from now on. Nothing
 * is redeployed (it already runs the current version). Its proxy gets the domains, certificates
 * and load balancing, and the old main server becomes an extra server. Serve moves the DNS
 * records and tunnel routes it manages; the user moves the rest (the result says which).
 */
export const setMainServer = (serviceId: string, serverId: string) => callAction<ActionResult<MainServerResult>>("main-server/setMainServer", [serviceId, serverId]);
