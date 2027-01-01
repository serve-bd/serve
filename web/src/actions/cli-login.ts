import { type ActionResult, callAction } from "@/lib/call-action";

/**
 * Approves a CLI sign-in for one of your organizations: makes an API token named after the
 * computer, with what your role there allows (everything for owners and admins).
 */
export const approveCliSignIn = (input: { code: string; organizationId: string }) => callAction<ActionResult>("cli-login/approveCliSignIn", [input]);

/** Denies a sign-in. Unknown, used, expired and answered codes all get the same answer. */
export const denyCliSignIn = (code: string) => callAction<ActionResult>("cli-login/denyCliSignIn", [code]);
