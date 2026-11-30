import { redirect } from "next/navigation";
import { asc, eq } from "drizzle-orm";
import { db, schema } from "@/server/db";
import { getSession } from "@/server/auth";
import { getSettings } from "@/server/settings";
import { memberAccess } from "@/server/permissions";
import { allowedGrants } from "@/lib/api-scopes";
import { getClient, redirectBack, validRedirect } from "@/server/oauth";
import { OAuthApproval } from "./oauth-approval";

export const metadata = { title: "Connect an app" };

const one = (v: string | string[] | undefined) => (Array.isArray(v) ? v[0] : v) ?? "";

/** OAuth authorization: a person lets an app (an AI tool) use Serve through the MCP server. */
export default async function AuthorizePage(props: PageProps<"/oauth/authorize">) {
  const params = await props.searchParams;
  const session = await getSession();
  if (!session) {
    const query = new URLSearchParams(Object.entries(params).map(([k, v]) => [k, one(v)])).toString();
    redirect(`/login?next=${encodeURIComponent(`/oauth/authorize?${query}`)}`);
  }
  const clientId = one(params.client_id);
  const client = await getClient(clientId);
  const problem = (title: string, description: string) => (
    <div className="rounded-[18px] border border-line bg-surface p-6 text-center shadow-sm">
      <h1 className="font-display text-[19px] font-semibold text-fg">{title}</h1>
      <p className="mt-2 text-[13px] leading-relaxed text-muted">{description}</p>
    </div>
  );
  if (!client) return problem("Unknown app", "This app is not registered with Serve, or it was removed. Start connecting again from the app.");
  // Without a valid return address the answer cannot go back: shown here, never sent anywhere.
  const redirectUri = one(params.redirect_uri) || (client.redirectUris.length === 1 ? client.redirectUris[0] : "");
  if (!client.redirectUris.includes(redirectUri) || !validRedirect(redirectUri))
    return problem("Wrong return address", "The app asked to be sent back to an address it did not register. Start connecting again from the app.");
  const state = one(params.state) || null;
  if (one(params.response_type) !== "code") redirect(redirectBack(redirectUri, { error: "unsupported_response_type", state }));
  const challenge = one(params.code_challenge);
  if (one(params.code_challenge_method) !== "S256" || !/^[A-Za-z0-9_-]{43}$/.test(challenge))
    redirect(redirectBack(redirectUri, { error: "invalid_request", error_description: "PKCE with S256 is required.", state }));

  const orgs = await db
    .select({ id: schema.organization.id, name: schema.organization.name })
    .from(schema.member)
    .innerJoin(schema.organization, eq(schema.member.organizationId, schema.organization.id))
    .where(eq(schema.member.userId, session.user.id))
    .orderBy(asc(schema.organization.name));
  const organizations = await Promise.all(
    orgs.map(async (o) => {
      const access = await memberAccess(o.id, session.user.id);
      const projects = await db
        .select({ id: schema.project.id, name: schema.project.name })
        .from(schema.project)
        .where(eq(schema.project.organizationId, o.id))
        .orderBy(asc(schema.project.name));
      return {
        ...o,
        allowed: access ? [...allowedGrants(access.permissions, access.roleId === "owner" || access.roleId === "admin")] : [],
        limitedToProjects: !!access?.projectIds,
        projects: projects.filter((p) => !access?.projectIds || access.projectIds.includes(p.id)),
      };
    }),
  );
  const active = session.session.activeOrganizationId as string | null | undefined;
  const back = new URL(redirectUri);
  const { apiEnabled } = await getSettings();

  return (
    <OAuthApproval
      appName={client.name}
      email={session.user.email}
      // Where the answer goes, without its query: shown so a look-alike app stands out.
      returnTo={`${back.host || `${back.protocol}//`}${back.pathname === "/" ? "" : back.pathname}`}
      request={{ clientId: client.id, redirectUri, state, codeChallenge: challenge }}
      organizations={organizations}
      defaultOrganization={organizations.find((o) => o.id === active)?.id ?? organizations[0]?.id ?? null}
      apiEnabled={apiEnabled}
    />
  );
}
