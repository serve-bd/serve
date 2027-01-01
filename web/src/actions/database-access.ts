import { type ActionResult, callAction } from "@/lib/call-action";
import type { Which } from "@/lib/api-types";

/**
 * Public access for a PostgreSQL database's pooler or read replicas: a public port (TLS only),
 * who may reach it, and a domain. The pooler's port and domain are on the database's server
 * (or its domain goes through a Cloudflare Tunnel); the replicas share one port on each server a
 * replica runs on, and their domain leads to all of those servers. The database itself is not
 * touched; the pooler or replicas start again with the new settings.
 */
export const setAddonAccess = (
  serviceId: string,
  which: Which,
  input: {
    open: boolean;
    /** Empty: a free one is picked. */
    port?: number | null;
    bind?: "0.0.0.0" | "127.0.0.1";
    allow?: string[] | null;
    domain?: string | null;
    /** The pooler only: carry the domain through this server's Cloudflare Tunnel instead of a port. */
    via?: "tunnel" | "direct";
  },
) =>
  callAction<
    ActionResult<{
      warnings: string[];
      port: number | null;
    }>
  >("database-access/setAddonAccess", [serviceId, which, input]);
