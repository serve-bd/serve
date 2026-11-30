import { redirect } from "next/navigation";
import { asc, eq } from "drizzle-orm";
import { db, schema } from "@/server/db";
import { getSession } from "@/server/auth";
import { getSettings } from "@/server/settings";
import { memberAccess } from "@/server/permissions";
import { allowedGrants } from "@/lib/api-scopes";
import { getClient, redirectBack, validRedirect } from "@/server/oauth";
import { AuthCard } from "../../_components/auth-card";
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
  const problem = (title: string, description: string) => <AuthCard eyebrow="Connect an app" title={title} description={description} />;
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
  const backShown = `${back.protocol}//${back.host}${back.pathname}`;
  const { apiEnabled } = await getSettings();

  return (
    <AuthCard
      eyebrow="Connect an app"
      title={`Allow ${client.name} to use Serve?`}
      description={
        <>
          It will act as <span className="text-fg-2">{session.user.email}</span>, with only what you choose here. The name &ldquo;{client.name}&rdquo; was given by the app itself.
          After you answer, you go to <span className="break-all font-mono text-[12.5px] text-fg-2">{backShown}</span>. Only allow an app you are connecting yourself right now, and
          only if that address belongs to it.
        </>
      }
      className="max-w-xl"
    >
      <OAuthApproval
        request={{ clientId: client.id, redirectUri, state, codeChallenge: challenge }}
        organizations={organizations}
        defaultOrganization={organizations.find((o) => o.id === active)?.id ?? organizations[0]?.id ?? null}
        apiEnabled={apiEnabled}
      />
    </AuthCard>
  );
}
