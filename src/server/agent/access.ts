import type { Permission } from "@/lib/permissions";
import { memberAccess } from "@/server/permissions";
import type { ApiAuth } from "@/server/api-auth";
import { AGENT_PRINCIPAL } from "@/server/api/principal";

/**
 * The rights the agent works with: the member's own, read again before every step, so a role
 * change or removal counts at once. Never "see secret values", whatever the role: what the agent
 * reads goes to the AI company. Null: no longer a member, or the role may not use the agent.
 */
export async function agentAuth(organizationId: string, userId: string): Promise<(ApiAuth & { roleName: string }) | null> {
  const access = await memberAccess(organizationId, userId);
  if (!access?.permissions.has("agent.use")) return null;
  const permissions = new Set<Permission>([...access.permissions].filter((p) => p !== "variables.view-secrets" && p !== "agent.use"));
  const { projectIds } = access;
  return {
    tokenId: AGENT_PRINCIPAL,
    organizationId,
    userId,
    permissions,
    admin: access.roleId === "owner" || access.roleId === "admin",
    projectIds,
    roleName: access.roleName,
    can: (p) => permissions.has(p),
    canAccessProject: (id) => !projectIds || projectIds.includes(id),
  };
}
