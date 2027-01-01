import { type ActionResult, callAction } from "@/lib/call-action";
import type { ProxyDefaults, ProxyKind, ProxySwitchState } from "@/lib/proxy-config";

/** Queue a switch to another reverse proxy; progress is stored on the server row. */
export const setProxyKind = (serverId: string, kind: ProxyKind) => callAction<ActionResult>("proxy-kind/setProxyKind", [serverId, kind]);

/** Current proxy kind and switch progress (polled while a switch runs). */
export const getProxySwitch = (serverId: string) =>
  callAction<
    ActionResult<{
      kind: ProxyKind;
      switch: ProxySwitchState | null;
    }>
  >("proxy-kind/getProxySwitch", [serverId]);

/** Save one proxy kind's settings for a server; applied (and validated) when that proxy is running. */
export const saveProxySettings = (serverId: string, kind: ProxyKind, input: unknown) => callAction<ActionResult>("proxy-kind/saveProxySettings", [serverId, kind, input]);

/** Add or change (and optionally rename) a custom configuration file. */
export const saveProxyFile = (
  serverId: string,
  kindInput: string,
  input: {
    originalName?: string | null;
    name: string;
    content: string;
  },
) => callAction<ActionResult>("proxy-kind/saveProxyFile", [serverId, kindInput, input]);

export const deleteProxyFile = (serverId: string, kindInput: string, name: string) => callAction<ActionResult>("proxy-kind/deleteProxyFile", [serverId, kindInput, name]);

/** Turn Serve's built-in catch-all (404 page or redirect), 503 page or HTTPS redirects on or off. */
export const saveProxyDefaults = (serverId: string, kindInput: string, input: ProxyDefaults) =>
  callAction<ActionResult>("proxy-kind/saveProxyDefaults", [serverId, kindInput, input]);

/** Change the proxy container itself (image, arguments, environment, volumes, ports). `null` resets to Serve's defaults. */
export const saveProxyContainer = (serverId: string, kindInput: string, input: unknown) => callAction<ActionResult>("proxy-kind/saveProxyContainer", [serverId, kindInput, input]);

/** Put a server's proxy settings back to what they were before a change in its history. */
export const restoreProxySettings = (serverId: string, changeId: string) => callAction<ActionResult>("proxy-kind/restoreProxySettings", [serverId, changeId]);
