import { type ActionResult, callAction } from "@/lib/call-action";
import type { MeshChange, MeshImpact } from "@/lib/api-types";

/** Join or leave the private network, or change the address other servers use. */
export const saveMesh = (
  serverId: string,
  input: {
    enabled: boolean;
    endpoint?: string;
    /** No public address (home internet, shared IP): the server connects out and others never dial it. */
    nat?: boolean;
    port?: number;
    /** On joining: private networks to put the server in (ids), and/or a new one to create for it. */
    networks?: string[];
    newNetwork?: string;
  },
) => callAction<ActionResult>("mesh/saveMesh", [serverId, input]);

/**
 * Join the private network straight into one network (a line drawn to a server that has not joined
 * yet). Other servers reach it at its public IP, else its SSH address; without either it connects
 * out (behind NAT). The address can be changed later on the server's Private network page.
 */
export const joinIntoNetwork = (networkId: string, serverId: string) =>
  callAction<
    ActionResult<{
      endpoint: string | null;
    }>
  >("mesh/joinIntoNetwork", [networkId, serverId]);

/** Rewrite every server's configuration now (after fixing a firewall, for example). */
export const resyncMesh = (serverId: string) => callAction<ActionResult>("mesh/resyncMesh", [serverId]);

/** Addresses a server can be reached at, to pick from instead of typing one. */
export const meshAddressOptions = (serverId: string) =>
  callAction<
    ActionResult<
      {
        address: string;
        label: string;
      }[]
    >
  >("mesh/meshAddressOptions", [serverId]);

/** Create a private network, optionally with servers in it. */
export const createNetwork = (name: string, serverIds?: string[]) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("mesh/createNetwork", [name, serverIds]);

export const renameNetwork = (networkId: string, name: string) => callAction<ActionResult>("mesh/renameNetwork", [networkId, name]);

/** Delete a private network: its servers stop reaching each other unless they share another one. */
export const deleteNetwork = (networkId: string) => callAction<ActionResult>("mesh/deleteNetwork", [networkId]);

/** Put a server in a private network or take it out. */
export const setNetworkMember = (networkId: string, serverId: string, member: boolean) => callAction<ActionResult>("mesh/setNetworkMember", [networkId, serverId, member]);

/** What stops working if a server leaves a network, a network is deleted, or a server leaves the private network. */
export const meshChangeImpact = (change: MeshChange) => callAction<ActionResult<MeshImpact>>("mesh/meshChangeImpact", [change]);

/** Remember where servers and networks sit on the private networks canvas (merged: only moved ones are sent). */
export const saveNetworkCanvas = (
  positions: Record<
    string,
    {
      x: number;
      y: number;
    }
  >,
) => callAction<ActionResult>("mesh/saveNetworkCanvas", [positions]);

/** Forget the private networks canvas layout. */
export const resetNetworkCanvas = () => callAction<ActionResult>("mesh/resetNetworkCanvas", []);
