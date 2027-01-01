import { type ActionResult, callAction } from "@/lib/call-action";

/** How the signed-in user can confirm it is them, and who they are (a provider return resumes only for the same user). */
export const identityMethods = () =>
  callAction<
    ActionResult<{
      /** The account has a password it can confirm with. */
      password: boolean;
      /** Linked sign-in providers that are still on, to sign in with again. */
      providers: {
        id: string;
        label: string;
      }[];
      userId: string;
      email: string;
    }>
  >("reauth/identityMethods", []);

/**
 * Checks the password and counts this sign-in as recent again, the way better-auth itself lets a
 * password stand in for a recent sign-in (deleting an account). better-auth measures that from the
 * session's start, so the start moves to now: the same session, device and open organization.
 */
export const confirmPassword = (password: string) => callAction<ActionResult>("reauth/confirmPassword", [password]);
