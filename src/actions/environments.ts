import { type ActionResult, callAction } from "@/lib/call-action";
import type { CloneSummary } from "@/lib/api-types";

/** Copy an environment and all its services into a new environment. Nothing is deployed. */
export const cloneEnvironmentAction = (
  environmentId: string,
  input: {
    name: string;
    generatedDomains?: boolean;
    copyData?: boolean;
  },
) => callAction<ActionResult<CloneSummary>>("environments/cloneEnvironmentAction", [environmentId, input]);

/** Deploy every service of an environment (after a clone, for example). Previews are left alone. */
export const deployEnvironment = (environmentId: string) =>
  callAction<
    ActionResult<{
      count: number;
    }>
  >("environments/deployEnvironment", [environmentId]);

/** Give each pull request preview of an app its own copy of a database (or turn that off). */
export const savePreviewDatabase = (
  serviceId: string,
  input: {
    sourceServiceId: string;
    variable: string;
    scrubSql?: string | null;
    mode?: "service" | "branch";
  } | null,
) => callAction<ActionResult>("environments/savePreviewDatabase", [serviceId, input]);
