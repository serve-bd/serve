import { type ActionResult, callAction } from "@/lib/call-action";

/** Save a project's deploy rules: which environments wait for approval, and when deploys are frozen. */
export const saveDeployRules = (
  projectId: string,
  input: {
    approval: {
      enabled: boolean;
      environmentIds: string[];
    };
    freeze: {
      now: {
        until: string | null;
        reason: string | null;
      } | null;
      windows: {
        days: number[];
        start: string;
        end: string;
      }[];
      timezone: string;
      environmentIds: string[];
    };
  },
) => callAction<ActionResult>("deploy-rules/saveDeployRules", [projectId, input]);

/** Let a deployment that waits for approval go ahead. A freeze still holds it back. */
export const approveDeployment = (deploymentId: string) => callAction<ActionResult>("deploy-rules/approveDeployment", [deploymentId]);

/** Turn down a deployment that waits for approval, optionally saying why. */
export const rejectDeployment = (deploymentId: string, reason?: string | null) => callAction<ActionResult>("deploy-rules/rejectDeployment", [deploymentId, reason]);

/**
 * A service's own approval: always wait, never wait, or follow the project (null). Only someone who
 * can approve deploys may change it, or a developer could take their service out of the rule.
 */
export const setServiceApproval = (serviceId: string, mode: "always" | "never" | null) => callAction<ActionResult>("deploy-rules/setServiceApproval", [serviceId, mode]);
