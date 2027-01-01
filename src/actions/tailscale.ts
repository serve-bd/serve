import { type ActionResult, callAction } from "@/lib/call-action";

export const connectTailnet = (input: {
  /** "-" is the default tailnet of the credentials. */
  tailnet: string;
  authType: "oauth" | "apikey";
  name?: string;
  clientId?: string;
  /** OAuth client secret or API access key; empty on an edit keeps the stored one. */
  secret?: string;
  tag?: string;
}) =>
  callAction<
    ActionResult<{
      id: string;
      devices: number;
    }>
  >("tailscale/connectTailnet", [input]);

/** New credentials or another tag for a tailnet; an empty secret keeps the stored one. Checked again. */
export const updateTailnet = (
  id: string,
  input: {
    /** "-" is the default tailnet of the credentials. */
    tailnet: string;
    authType: "oauth" | "apikey";
    name?: string;
    clientId?: string;
    /** OAuth client secret or API access key; empty on an edit keeps the stored one. */
    secret?: string;
    tag?: string;
  },
) => callAction<ActionResult>("tailscale/updateTailnet", [id, input]);

/** Calls the API now (list devices), so a revoked key or a deleted client shows. */
export const testTailnet = (id: string) => callAction<ActionResult<string>>("tailscale/testTailnet", [id]);

/**
 * Disconnect a tailnet. Servers keep running: one that has another way in (its address, or its
 * tunnel) goes back to it; one added through Tailscale shows as unreachable, saying why.
 */
export const removeTailnet = (id: string) => callAction<ActionResult>("tailscale/removeTailnet", [id]);

/** Add a server that Serve reaches only through Tailscale. It joins by running the returned command. */
export const createTailscaleServer = (input: { name: string; username: string; sshPort: number; tailnetId: string; origin: string }) =>
  callAction<
    ActionResult<{
      id: string;
      command: string;
      expiresAt: string;
    }>
  >("tailscale/createTailscaleServer", [input]);

/**
 * A join command that puts an existing server in a tailnet (or again, after it was reinstalled).
 * Until it ran, the server is reached as before.
 */
export const tailscaleJoinCommand = (serverId: string, tailnetId: string, originUrl: string) =>
  callAction<
    ActionResult<{
      command: string;
      expiresAt: string;
    }>
  >("tailscale/tailscaleJoinCommand", [serverId, tailnetId, originUrl]);

/**
 * Puts a server Serve reaches now in the tailnet by itself (over SSH, or on the dashboard's own
 * machine through the host). `force` moves a machine that is in another tailnet.
 */
export const connectThroughTailscale = (serverId: string, tailnetId: string, force?: boolean) =>
  callAction<
    ActionResult<
      | {
          address: string;
          moveNeeded: boolean;
          message?: undefined;
        }
      | {
          address: null;
          moveNeeded: boolean;
          message: string;
        }
    >
  >("tailscale/connectThroughTailscale", [serverId, tailnetId, force]);

/**
 * Serve stops using the tailnet for this server and reaches it as before (its address or tunnel).
 * `removeDevice` also takes the machine out of the tailnet.
 */
export const stopUsingTailscale = (serverId: string, removeDevice?: boolean) => callAction<ActionResult>("tailscale/stopUsingTailscale", [serverId, removeDevice]);
