import { type ActionResult, callAction } from "@/lib/call-action";
import type { Applied, StackPlan } from "@/lib/api-types";

/** What `up` would do, changing nothing. */
export const planStackAction = (
  environmentId: string,
  input: {
    text: string;
    values?: Record<string, string>;
    files?: Record<string, string>;
    folder?: string;
  },
  options?: {
    force?: boolean;
    removeOrphans?: boolean;
    /** Deploy services that did not change too. */
    redeploy?: boolean;
    dashboard?: boolean;
    /** Make the changes without deploying them. */
    noDeploy?: boolean;
    trigger?: "manual" | "api" | "cli";
  },
) => callAction<ActionResult<StackPlan>>("stacks/planStackAction", [environmentId, input, options]);

/**
 * Creates and updates the stack's services, then deploys them wave by wave (unless noDeploy).
 * Folders the CLI uploads are listed in `uploads`: the run waits for them.
 */
export const upStack = (
  environmentId: string,
  input: {
    text: string;
    values?: Record<string, string>;
    files?: Record<string, string>;
    folder?: string;
  },
  options?: {
    force?: boolean;
    removeOrphans?: boolean;
    /** Deploy services that did not change too. */
    redeploy?: boolean;
    dashboard?: boolean;
    /** Make the changes without deploying them. */
    noDeploy?: boolean;
    trigger?: "manual" | "api" | "cli";
  },
) =>
  callAction<
    ActionResult<{
      plan: StackPlan;
      services: Applied[];
      runId: string | null;
    }>
  >("stacks/upStack", [environmentId, input, options]);
