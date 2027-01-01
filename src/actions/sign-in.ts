import { type ActionResult, callAction } from "@/lib/call-action";

/** Test an issuer from the settings form. */
export const testOidcIssuer = (issuer: string) =>
  callAction<
    ActionResult<{
      issuer: string;
      authorization: string;
    }>
  >("sign-in/testOidcIssuer", [issuer]);

export const saveSsoProvider = (
  id: string,
  input: {
    enabled: boolean;
    clientId: string;
    allowSignUp: boolean;
    /** Empty keeps the saved secret. */
    clientSecret?: string;
    allowedDomains?: string[];
    allowedOrgs?: string[];
    githubOrgs?: {
      org: string;
      organizationId?: string | null;
      role?: "member" | "admin";
      roleId?: string | null;
    }[];
    defaultOrganizationId?: string | null;
    defaultRole?: "member" | "admin";
    defaultRoleId?: string | null;
    issuer?: string;
    scopes?: string[];
    label?: string;
    tenantId?: string;
    preset?: "gitea" | "keycloak" | "authentik" | "okta" | "auth0" | "zitadel" | "pocket-id" | "authelia" | "kanidm" | "casdoor" | "logto" | "dex" | "infomaniak";
  },
) => callAction<ActionResult>("sign-in/saveSsoProvider", [id, input]);

export const removeSsoProvider = (id: string) => callAction<ActionResult>("sign-in/removeSsoProvider", [id]);

/** Turn a configured provider on or off without removing its settings; optionally sign out its users. */
export const setSsoProviderEnabled = (id: string, enabled: boolean, signOut?: boolean) =>
  callAction<
    ActionResult<{
      signedOut: number;
    }>
  >("sign-in/setSsoProviderEnabled", [id, enabled, signOut]);

export const setPasswordLogin = (enabled: boolean, signOut?: boolean) =>
  callAction<
    ActionResult<{
      signedOut: number;
    }>
  >("sign-in/setPasswordLogin", [enabled, signOut]);
