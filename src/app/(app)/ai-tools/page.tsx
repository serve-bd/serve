import { and, desc, eq, isNotNull } from "drizzle-orm";
import { requireOrg } from "@/server/auth";
import { db, schema } from "@/server/db";
import { getSettings } from "@/server/settings";
import { publicBaseUrl } from "@/server/git/github-app";
import { AiTools } from "./ai-tools";

export const metadata = { title: "AI tools" };

/** How to connect AI tools to the MCP server, and the apps connected to it. */
export default async function AiToolsPage() {
  const ctx = await requireOrg();
  const [apps, baseUrl, { apiEnabled }] = await Promise.all([
    db
      .select({
        id: schema.apiToken.id,
        name: schema.apiToken.name,
        scopes: schema.apiToken.scopes,
        projectIds: schema.apiToken.projectIds,
        expiresAt: schema.apiToken.expiresAt,
        lastUsedAt: schema.apiToken.lastUsedAt,
        createdAt: schema.apiToken.createdAt,
        userName: schema.user.name,
      })
      .from(schema.apiToken)
      .innerJoin(schema.user, eq(schema.apiToken.userId, schema.user.id))
      // Members who do not manage members only see their own, as in Keys & tokens.
      .where(
        and(
          eq(schema.apiToken.organizationId, ctx.org.id),
          isNotNull(schema.apiToken.oauthClientId),
          ctx.can("members.manage") ? undefined : eq(schema.apiToken.userId, ctx.user.id),
        ),
      )
      .orderBy(desc(schema.apiToken.createdAt)),
    publicBaseUrl(),
    getSettings(),
  ]);
  return (
    <AiTools
      mcpUrl={`${baseUrl.replace(/\/$/, "")}/api/mcp`}
      apiEnabled={apiEnabled}
      apps={apps.map((a) => ({
        ...a,
        expiresAt: a.expiresAt?.toISOString() ?? null,
        lastUsedAt: a.lastUsedAt?.toISOString() ?? null,
        createdAt: a.createdAt.toISOString(),
      }))}
    />
  );
}
