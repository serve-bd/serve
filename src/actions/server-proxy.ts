import { type ActionResult, callAction } from "@/lib/call-action";

/**
 * Validate with nginx -t and apply on every server, or return the nginx error
 * without changing anything. Custom directives are shared by all proxies, so
 * this action takes no server id.
 */
export const saveProxyCustomConfig = (config: string) => callAction<ActionResult>("server-proxy/saveProxyCustomConfig", [config]);

export const reloadProxyNow = (serverId: string) => callAction<ActionResult>("server-proxy/reloadProxyNow", [serverId]);

export const restartProxyNow = (serverId: string) => callAction<ActionResult>("server-proxy/restartProxyNow", [serverId]);

/** Recreate (if needed) and regenerate every site file on one server's proxy. */
export const rebuildProxyNow = (serverId: string) => callAction<ActionResult>("server-proxy/rebuildProxyNow", [serverId]);

export const getSiteFile = (serverId: string, file: string) => callAction<ActionResult<string>>("server-proxy/getSiteFile", [serverId, file]);

export const getProxyLogs = (serverId: string) => callAction<ActionResult<{ text: string; time?: string }[]>>("server-proxy/getProxyLogs", [serverId]);

/** Stop the proxy; every site on the server goes offline until it is started again. */
export const stopProxyNow = (serverId: string) => callAction<ActionResult>("server-proxy/stopProxyNow", [serverId]);

export const startProxyNow = (serverId: string) => callAction<ActionResult>("server-proxy/startProxyNow", [serverId]);

/** Turn trusted proxies on (ranges, header, Cloudflare) or off (null) and apply them to the server's proxy. */
export const saveTrustedProxies = (
  serverId: string,
  input: {
    ranges: string[];
    header: string;
    cloudflare: boolean;
    machine?: boolean;
  } | null,
) => callAction<ActionResult>("server-proxy/saveTrustedProxies", [serverId, input]);
