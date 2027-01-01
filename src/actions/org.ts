import { type ActionResult, callAction } from "@/lib/call-action";

export const switchOrganization = (organizationId: string) => callAction<ActionResult>("org/switchOrganization", [organizationId]);

export const createOrg = (name: string) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("org/createOrg", [name]);

export const updateOrg = (input: { name: string; logo?: string | null }) => callAction<ActionResult>("org/updateOrg", [input]);

export const deleteOrg = () => callAction<ActionResult>("org/deleteOrg", []);

export const inviteMember = (input: { email: string; roleId?: string; role?: "member" | "owner" | "admin" }) =>
  callAction<
    ActionResult<
      | {
          id: null;
          added: boolean;
          emailed: boolean;
          emailError: null;
        }
      | {
          id: string;
          added: boolean;
          emailed: boolean;
          emailError: string | null;
        }
    >
  >("org/inviteMember", [input]);

export const revokeInvitation = (id: string) => callAction<ActionResult>("org/revokeInvitation", [id]);

/** Give a member a built-in or custom role. */
export const setMemberRole = (memberId: string, roleId: string) => callAction<ActionResult>("org/setMemberRole", [memberId, roleId]);

/** Limit a member to some projects, or give back access to all (null). */
export const setMemberProjects = (memberId: string, projectIds: string[] | null) => callAction<ActionResult>("org/setMemberProjects", [memberId, projectIds]);

export const removeMember = (memberId: string) =>
  callAction<
    ActionResult<{
      self: boolean;
    }>
  >("org/removeMember", [memberId]);

/** Create or update a custom role. Only admins define roles. */
export const saveRole = (
  roleId: string | null,
  input: {
    name: string;
    permissions: string[];
    description?: string;
  },
) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("org/saveRole", [roleId, input]);

/** Delete a custom role; its members become Viewers, so only when that gives them nothing more. */
export const deleteRole = (roleId: string) => callAction<ActionResult>("org/deleteRole", [roleId]);

/** Permissions of a built-in role that organizations may adjust (Developer, Viewer). Owner and Admin stay complete. */
export const saveBuiltinPermissions = (role: string, permissions: string[]) => callAction<ActionResult>("org/saveBuiltinPermissions", [role, permissions]);

/** Create a token for yourself. It can never do more than your role allows. */
export const createApiToken = (input: {
  name: string;
  /** Permissions (see src/lib/permissions.ts) and "admin"; the old scope names still work. */
  scopes: string[];
  expiresInDays: number | null;
  projectIds: string[] | null;
}) =>
  callAction<
    ActionResult<{
      token: string;
    }>
  >("org/createApiToken", [input]);

/** Switch a token off for now, or on again: your own, or anyone's with "manage members". */
export const setApiTokenPaused = (id: string, paused: boolean) => callAction<ActionResult>("org/setApiTokenPaused", [id, paused]);

/**
 * Give your own token a new secret; its name, permissions and projects stay. Only its owner: the
 * token acts as that person, so nobody else may ever hold its secret.
 */
export const rotateApiToken = (
  id: string,
  input: {
    /** How long the old secret still works. */
    keepOldHours?: number;
    /** Days from now, null for no end; left out, the date stays. */
    expiresInDays?: number | null;
  },
) =>
  callAction<
    ActionResult<{
      token: string;
    }>
  >("org/rotateApiToken", [id, input]);

/** Revoke your own token, or anyone's with "manage members". */
export const revokeApiToken = (id: string) => callAction<ActionResult>("org/revokeApiToken", [id]);

/** Let a repository's CI jobs sign in for an hour at a time, with nothing secret saved there. */
export const createCiTrust = (input: {
  projectIds: string[] | null;
  /** Permissions (see src/lib/permissions.ts) and "admin"; the old scope names still work. */
  scopes: string[];
  provider: "gitlab" | "github";
  host: string | null;
  repository: string;
  branch: string | null;
  environment: string | null;
}) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("org/createCiTrust", [input]);

export const deleteCiTrust = (id: string) => callAction<ActionResult>("org/deleteCiTrust", [id]);
