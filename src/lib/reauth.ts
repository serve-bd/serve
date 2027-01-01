type AuthError = { code?: string | null; message?: string | null; status?: number } | null | undefined;

/** better-auth's error for a change that needs a recent sign-in. */
export function needsFreshSession(error: AuthError) {
  return error?.code === "SESSION_NOT_FRESH" || error?.code === "SESSION_EXPIRED";
}

/** A sentence for an error from an account change; never better-auth's raw codes. */
export function authErrorMessage(error: AuthError, fallback: string) {
  if (!error) return fallback;
  if (needsFreshSession(error)) return "Confirm it's you to continue.";
  if (error.code === "UNAUTHORIZED" || error.status === 401) return "You were signed out. Sign in again to continue.";
  if (error.code === "TOO_MANY_REQUESTS" || error.status === 429) return error.message || "Too many tries. Wait a few minutes and try again.";
  const message = error.message?.trim();
  // A bare code or an unhelpful default reads worse than the fallback.
  if (!message || /^[A-Z_]+$/.test(message) || /session is not fresh/i.test(message)) return fallback;
  return message;
}

/** The OAuth return of a provider confirmation: back to the Account page, which resumes. */
export const REAUTH_RETURN = "/account";
export const REAUTH_ERROR_RETURN = "/account?reauth=failed";

/** A delete refused until the user signs in again (accounts without a password): the page asks, then tries again. */
export const DELETE_REAUTH = "Confirm it's you to delete this: sign in again.";
