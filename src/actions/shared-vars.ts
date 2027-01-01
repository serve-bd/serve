import { type ActionResult, callAction } from "@/lib/call-action";

/** Organization variables, used as ${{org.KEY}}. Only admins change them. */
export const saveOrgSharedVars = (
  vars: {
    key: string;
    value: string;
  }[],
) => callAction<ActionResult>("shared-vars/saveOrgSharedVars", [vars]);

/** Project variables, used as ${{project.KEY}} in every environment of the project. */
export const saveProjectSharedVars = (
  projectId: string,
  vars: {
    key: string;
    value: string;
  }[],
) => callAction<ActionResult>("shared-vars/saveProjectSharedVars", [projectId, vars]);

/**
 * The organization's variables of one server, used as ${{server.KEY}} by its services there. Only
 * admins change them, like organization variables.
 */
export const saveServerVars = (
  serverId: string,
  vars: {
    key: string;
    value: string;
  }[],
) => callAction<ActionResult>("shared-vars/saveServerVars", [serverId, vars]);

/**
 * Redeploys running services that reference the scope (${{org.…}}, ${{team.…}} or ${{project.…}}).
 * Organization and project variables are never injected on their own, so other services are unaffected.
 */
export const redeployReferencing = (
  scope:
    | "org"
    | {
        projectId: string;
      }
    | {
        serverId: string;
      },
) =>
  callAction<
    ActionResult<{
      count: number;
    }>
  >("shared-vars/redeployReferencing", [scope]);
