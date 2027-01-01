import { type ActionResult, callAction } from "@/lib/call-action";

export const createPrivateKey = (input: {
  name: string;
  description?: string;
  /** Paste an existing key; leave empty to generate a new one of `kind`. */
  privateKey?: string;
  kind?: "ed25519" | "quantum-safe";
}) =>
  callAction<
    ActionResult<{
      id: string;
      publicKey: string;
      fingerprint: string;
    }>
  >("servers/createPrivateKey", [input]);

export const deletePrivateKey = (id: string) => callAction<ActionResult>("servers/deletePrivateKey", [id]);

/**
 * Replaces a key on every server that uses it: makes a new one, puts it on each server and checks
 * it, then retires the old key. Called on a new key that is not on all servers yet, it goes on
 * with the ones that are left.
 */
export const rotatePrivateKey = (
  id: string,
  input?: {
    /** Take the old key off the servers once the new one works. */
    removeOld?: boolean;
    /** Kind of the new key; the old one's when left out. */
    kind?: "ed25519" | "quantum-safe";
  },
) =>
  callAction<
    ActionResult<{
      id: string;
      publicKey: string;
      fingerprint: string;
    }>
  >("servers/rotatePrivateKey", [id, input]);

export const createServer = (input: { host: string; port: number; name: string; description?: string | null; username: string; privateKeyId: string; dataDir?: string }) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("servers/createServer", [input]);

export const updateServer = (
  id: string,
  input: {
    name?: string;
    host?: string;
    port?: number;
    username?: string;
    privateKeyId?: string;
    dataDir?: string;
    sslipFallback?: boolean;
    /** 0: the proxy takes no port on the machine (Cloudflare Tunnels still reach it). */
    proxyHttpPort?: number;
    proxyHttpsPort?: number;
    organizationIds?: string[] | null;
    /** Root admins only: hand the server to an organization, or back to the instance (null). */
    ownerOrganizationId?: string | null;
    buildConcurrency?: number;
    /** Minutes; null for Serve's default. */
    deployTimeoutMinutes?: number | null;
    /** Waiting deployments; null for no limit. */
    deployQueueLimit?: number | null;
    imageRetention?: number;
    metricsRetentionHours?: number;
    metricsEnabled?: boolean;
    imageScan?: boolean;
    description?: string | null;
    publicIp?: string | null;
    wildcardDomain?: string | null;
  },
) => callAction<ActionResult>("servers/updateServer", [id, input]);

/** Connects, checks Docker (optionally installs it) and starts the proxy. */
export const validateServer = (
  id: string,
  opts?: {
    installDocker?: boolean;
  },
) => callAction<ActionResult>("servers/validateServer", [id, opts]);

/** Forgets the pinned SSH host key (after reinstalling the server). */
export const resetHostKey = (id: string) => callAction<ActionResult>("servers/resetHostKey", [id]);

/**
 * Remove a server. With services on it, `services` says what happens to them: "stop" deletes them
 * and their containers (with their data when `removeData`), "keep" leaves them running on the
 * machine while Serve forgets them (the proxy stays too, so their domains keep working).
 */
export const deleteServer = (
  id: string,
  opts?: {
    removeTailnetDevice?: boolean;
    services?: "stop" | "keep";
    removeData?: boolean;
    removeProxy?: boolean;
    removeTunnels?: boolean;
    password?: string | null;
  },
) => callAction<ActionResult>("servers/deleteServer", [id, opts]);

/** Checks the server for operating system updates (in the background). Installs nothing. */
export const checkOsUpdatesAction = (serverId: string) => callAction<ActionResult>("servers/checkOsUpdatesAction", [serverId]);

/** Installs updates: "all" (without Docker's packages) or the named packages. */
export const installOsUpdatesAction = (serverId: string, what: string[] | "all") => callAction<ActionResult>("servers/installOsUpdatesAction", [serverId, what]);

/** Make a server the organization's default: new services go there unless someone picks another. */
export const makeDefaultServer = (serverId: string) => callAction<ActionResult>("servers/makeDefaultServer", [serverId]);
