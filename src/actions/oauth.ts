import { type ActionResult, callAction } from "@/lib/call-action";

/** Approves an app: a single-use code, sent back to the app, which exchanges it for an API token. */
export const approveOAuth = (input: {
  clientId: string;
  redirectUri: string;
  state: string | null;
  codeChallenge: string;
  organizationId: string;
  scopes: string[];
  projectIds: string[] | null;
  tokenDays: number | null;
}) =>
  callAction<
    ActionResult<{
      redirect: string;
    }>
  >("oauth/approveOAuth", [input]);

/** Turns an app down: it is sent back with access_denied. */
export const denyOAuth = (input: { clientId: string; redirectUri: string; state: string | null }) =>
  callAction<
    ActionResult<{
      redirect: string;
    }>
  >("oauth/denyOAuth", [input]);
