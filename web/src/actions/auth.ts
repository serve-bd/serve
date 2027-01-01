import { type ActionResult, callAction } from "@/lib/call-action";

export const setupInstance = (input: { name: string; email: string; password: string }) => callAction<ActionResult>("auth/setupInstance", [input]);

/** New user accepting an invite: create the account, join, and sign in. */
export const acceptInviteWithSignup = (input: { invitationId: string; name: string; password: string }) =>
  callAction<
    ActionResult<{
      organizationId: string;
    }>
  >("auth/acceptInviteWithSignup", [input]);

/** Signed-in user accepting an invite. */
export const acceptInvite = (invitationId: string) =>
  callAction<
    ActionResult<{
      organizationId: string;
    }>
  >("auth/acceptInvite", [invitationId]);
