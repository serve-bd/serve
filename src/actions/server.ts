import { type ActionResult, callAction } from "@/lib/call-action";

export const saveServerSettings = (input: {
  instanceName?: string;
  serverIp?: string;
  wildcardDomain?: string;
  sslipFallback?: boolean;
  dashboardDomain?: string;
  dashboardHttps?: boolean;
  dashboardCertificateId?: string | null;
  acmeEmail?: string;
  acmeStaging?: boolean;
  allowOrganizationCreation?: boolean;
  domainVerification?: boolean;
  dashboardTunnelId?: string | null;
  /** The dashboard should use a tunnel, even while none is available (it reconnects later). */
  dashboardWantsTunnel?: boolean;
  timezone?: string;
  proxyCustomConfig?: string;
  dashboardAllowlist?: string[];
  apiEnabled?: boolean;
  apiRateLimit?: number;
  cleanupEnabled?: boolean;
  cleanupIntervalHours?: number;
  cleanupDiskThreshold?: number;
  cleanupBuildCacheDays?: number;
  cleanupUnusedImages?: boolean;
  cleanupUnusedVolumes?: boolean;
  cleanupUnusedNetworks?: boolean;
}) => callAction<ActionResult>("server/saveServerSettings", [input]);

export const detectIp = () => callAction<ActionResult<string>>("server/detectIp", []);

export const checkDns = (host: string) =>
  callAction<
    ActionResult<{
      records: string[];
      pointsHere: boolean;
    }>
  >("server/checkDns", [host]);

export const finishOnboarding = () => callAction<ActionResult>("server/finishOnboarding", []);

/** Queues a full cleanup on one server (the local server by default). */
export const runCleanup = (serverId?: string) => callAction<ActionResult>("server/runCleanup", [serverId]);
