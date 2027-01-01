import { type ActionResult, callAction } from "@/lib/call-action";
import type { ServerInfo, ServerStatus } from "@/lib/api-types";

/** Status and setup log of a server, polled while it is validated. */
export const getServerProgress = (serverId: string) =>
  callAction<
    ActionResult<{
      tunnel: {
        connectedAt: string | null;
        joined: boolean;
      } | null;
      tailscale: {
        joined: boolean;
        address: string | null;
      } | null;
      status: ServerStatus;
      statusMessage: string | null;
      setupLog: string;
      info: ServerInfo;
      hostKey: string | null;
    }>
  >("servers-ui/getServerProgress", [serverId]);
