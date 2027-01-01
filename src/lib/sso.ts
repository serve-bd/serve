/**
 * Single sign-on for the dashboard: GitHub, Google, Microsoft, GitLab, Bitbucket and one OpenID
 * Connect provider (a company login). Stored in the `signIn` setting; client secrets are encrypted.
 */

export type SsoProviderId = "github" | "google" | "microsoft" | "gitlab" | "bitbucket" | "oidc";

/**
 * Microsoft's shared sign-in endpoints: any work or school account (organizations), any personal
 * account (consumers), or both (common). Anything else names one organization (a tenant).
 */
export const MICROSOFT_SHARED_TENANTS = ["organizations", "common", "consumers"];

/** OpenID Connect providers with a known setup: where the issuer is, and how the button reads. */
export const OIDC_PRESETS = [
  { id: "keycloak", name: "Keycloak", issuer: "https://auth.example.com/realms/<realm>" },
  { id: "authentik", name: "Authentik", issuer: "https://auth.example.com/application/o/<app-slug>/" },
  { id: "okta", name: "Okta", issuer: "https://<your-org>.okta.com" },
  { id: "auth0", name: "Auth0", issuer: "https://<tenant>.auth0.com" },
  { id: "zitadel", name: "Zitadel", issuer: "https://<instance>.zitadel.cloud" },
  { id: "pocket-id", name: "Pocket ID", issuer: "https://id.example.com" },
  { id: "authelia", name: "Authelia", issuer: "https://auth.example.com" },
  { id: "kanidm", name: "Kanidm", issuer: "https://idm.example.com/oauth2/openid/<client-id>" },
  { id: "casdoor", name: "Casdoor", issuer: "https://door.example.com" },
  { id: "logto", name: "Logto", issuer: "https://auth.example.com/oidc" },
  { id: "dex", name: "Dex", issuer: "https://dex.example.com" },
  { id: "gitea", name: "Gitea or Forgejo", issuer: "https://git.example.com" },
  { id: "infomaniak", name: "Infomaniak", issuer: "https://login.infomaniak.com" },
] as const;

type OidcPresetId = (typeof OIDC_PRESETS)[number]["id"];

type SsoRole = "member" | "admin";

type SsoProvider = {
  enabled: boolean;
  clientId: string;
  /** Encrypted. */
  clientSecret: string;
  /** Create accounts for people who have none yet. Off: only existing users can sign in. */
  allowSignUp: boolean;
  /** Only emails from these domains may sign in, sign up or link (empty: any). */
  allowedDomains: string[];
  /** GitHub only: only active members of these GitHub organizations may sign in, and they may sign up. */
  allowedOrgs?: string[];
  /** GitHub only: per GitHub organization, the organization and role its members get. */
  githubOrgs?: GithubOrgRule[];
  /** New accounts join this organization with `defaultRole`; null: no organization until invited. */
  defaultOrganizationId: string | null;
  defaultRole: SsoRole;
  /** Role for new members when `defaultRole` is member: developer, viewer or a custom role id. */
  defaultRoleId?: string | null;
  /** OpenID Connect: the issuer. GitLab: the server's address for a GitLab of your own (empty: gitlab.com). */
  issuer?: string;
  /** Microsoft only: the organization (tenant ID or domain), or organizations, common or consumers. */
  tenantId?: string;
  /** OpenID Connect only: the known provider it was set up as (setup help and the button's name). */
  preset?: OidcPresetId;
  scopes?: string[];
  /** Button text, like "Sign in with Acme". */
  label?: string;
};

/** Members of a GitHub organization join `organizationId` (if set) with this role. */
type GithubOrgRule = { org: string; organizationId: string | null; role: SsoRole; roleId: string | null };

export const providerNames: Record<SsoProviderId, string> = {
  github: "GitHub",
  google: "Google",
  microsoft: "Microsoft",
  gitlab: "GitLab",
  bitbucket: "Bitbucket",
  oidc: "OpenID Connect",
};

/** A provider's name as people see it: the company login's own label or preset name. */
export function displayName(id: SsoProviderId, p: SsoProvider | undefined) {
  if (id !== "oidc") return providerNames[id];
  return p?.label?.trim() || OIDC_PRESETS.find((x) => x.id === p?.preset)?.name || providerNames.oidc;
}

/** A provider as the settings page sees it: never the secret. */
export type ProviderView = Omit<SsoProvider, "clientSecret"> & { hasSecret: boolean };
