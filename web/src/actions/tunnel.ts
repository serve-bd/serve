import { type ActionResult, callAction } from "@/lib/call-action";

/** Add a server without a public address. It joins by running the returned command. */
export const createTunnelServer = (input: {
  name: string;
  username: string;
  sshPort: number;
  /** Address of this Serve machine the server connects to (public IP or host name). */
  address: string;
  /** The dashboard's address as the browser sees it: the join command downloads from it. */
  origin: string;
}) =>
  callAction<
    ActionResult<{
      id: string;
      command: string;
      expiresAt: string;
    }>
  >("tunnel/createTunnelServer", [input]);

/** A new join command for a server that connects out (the old one stops working). */
export const newJoinCommand = (serverId: string, origin: string, address?: string) =>
  callAction<
    ActionResult<{
      command: string;
      expiresAt: string;
    }>
  >("tunnel/newJoinCommand", [serverId, origin, address]);
