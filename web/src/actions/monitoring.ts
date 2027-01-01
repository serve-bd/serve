import { type ActionResult, callAction } from "@/lib/call-action";
import type { CheckResult } from "@/lib/api-types";

/** Create or update the uptime check of a service. */
export const saveMonitor = (
  serviceId: string,
  input: {
    enabled: boolean;
    kind: "http" | "container";
    expectedStatus: string;
    intervalSeconds: number;
    timeoutMs: number;
    failureThreshold: number;
    url?: string | null;
    path?: string;
    keyword?: string | null;
  },
) => callAction<ActionResult>("monitoring/saveMonitor", [serviceId, input]);

/** Run the check once now and return its result (does not wait for the worker). */
export const checkMonitorNow = (serviceId: string) => callAction<ActionResult<CheckResult>>("monitoring/checkMonitorNow", [serviceId]);

/** Resource alert thresholds of a server (Root admins). */
export const saveServerAlerts = (
  serverId: string,
  input: {
    enabled: boolean;
    diskWarn: number;
    diskCritical: number;
    memory: number;
    cpu: number;
    cpuMinutes: number;
  },
) => callAction<ActionResult>("monitoring/saveServerAlerts", [serverId, input]);

/** Turn the request log of a service on or off, and choose what it keeps and for how long. */
export const saveRequestLog = (
  serviceId: string,
  input: {
    enabled: boolean;
    days: number;
    statuses: (3 | 5 | 4 | 2)[];
    ips: boolean;
  },
) => callAction<ActionResult>("monitoring/saveRequestLog", [serviceId, input]);

/** Delete every request kept for a service (and its previews). */
export const deleteRequestLog = (serviceId: string) => callAction<ActionResult>("monitoring/deleteRequestLog", [serviceId]);
