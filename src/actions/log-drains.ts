import { type ActionResult, callAction } from "@/lib/call-action";

export const addLogDrain = (input: {
  name: string;
  kind: "http" | "loki" | "elasticsearch" | "splunk" | "syslog" | "cloudwatch";
  url: string;
  /** Empty keeps the stored value when editing. */
  headerName: string;
  headerValue: string;
  username: string;
  password: string;
  projectIds: string[];
  index: string;
  sourcetype: string;
  serviceIds?: string[];
  insecure?: boolean;
}) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("log-drains/addLogDrain", [input]);

export const updateLogDrain = (
  id: string,
  input: {
    name: string;
    kind: "http" | "loki" | "elasticsearch" | "splunk" | "syslog" | "cloudwatch";
    url: string;
    /** Empty keeps the stored value when editing. */
    headerName: string;
    headerValue: string;
    username: string;
    password: string;
    projectIds: string[];
    index: string;
    sourcetype: string;
    serviceIds?: string[];
    insecure?: boolean;
  },
) => callAction<ActionResult>("log-drains/updateLogDrain", [id, input]);

export const setLogDrainEnabled = (id: string, enabled: boolean) => callAction<ActionResult>("log-drains/setLogDrainEnabled", [id, enabled]);

/**
 * From a service's settings: send its logs to a drain, or stop. A drain that covers the service's
 * whole project already sends them: that is changed on the drain itself.
 */
export const setServiceLogDrain = (drainId: string, serviceId: string, on: boolean) => callAction<ActionResult>("log-drains/setServiceLogDrain", [drainId, serviceId, on]);

export const deleteLogDrain = (id: string) => callAction<ActionResult>("log-drains/deleteLogDrain", [id]);

/** Send one sample line from the dashboard, the way Vector sends them, and report the answer. */
export const testLogDrain = (id: string) => callAction<ActionResult>("log-drains/testLogDrain", [id]);
