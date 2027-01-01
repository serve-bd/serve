import { type ActionResult, callAction } from "@/lib/call-action";

/** Add someone who already has an account to an organization, without an invite. */
export const addUserToOrganization = (organizationId: string, userId: string, roleId: string) =>
  callAction<ActionResult>("instance-members/addUserToOrganization", [organizationId, userId, roleId]);

/** Change the role of a member of any organization. */
export const setOrganizationMemberRole = (organizationId: string, memberId: string, roleId: string) =>
  callAction<ActionResult>("instance-members/setOrganizationMemberRole", [organizationId, memberId, roleId]);

/** Remove a member from any organization. Their account stays. */
export const removeOrganizationMember = (organizationId: string, memberId: string) =>
  callAction<ActionResult>("instance-members/removeOrganizationMember", [organizationId, memberId]);
