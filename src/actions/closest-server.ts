import { type ActionResult, callAction } from "@/lib/call-action";

/**
 * Turn Closest server on: one Cloudflare Tunnel with a connector on every server of the app, and
 * the app's domains in `accountId`'s zones pointed at it. Load balancing goes off: each server
 * serves its own visitors. Domains outside the account keep going to the main server.
 */
export const enableClosestServer = (serviceId: string, accountId: string) =>
  callAction<
    ActionResult<{
      moved: string[];
      stay: string[];
      warnings: string[];
    }>
  >("closest-server/enableClosestServer", [serviceId, accountId]);

/**
 * Turn Closest server off: every domain goes back to how it was reached before it was turned on
 * (its server tunnel, its A record, now to the main server's IP, or no record), and load balancing
 * to what it was. A domain added meanwhile, or whose tunnel is gone, goes to the main server the
 * usual way: its own tunnel of the account, or its public IP. Refused up front when a domain would
 * have nowhere to go; one that fails to move keeps the shared tunnel running.
 */
export const disableClosestServer = (serviceId: string) =>
  callAction<
    ActionResult<{
      warnings: string[];
    }>
  >("closest-server/disableClosestServer", [serviceId]);
