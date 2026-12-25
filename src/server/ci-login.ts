import { and, eq, isNotNull, isNull, lt, or } from "drizzle-orm";
import { CI_PROVIDERS, CI_TOKEN_MINUTES, ciIssuer, ciMismatch, ciRef, ciRepositoryId } from "@/lib/ci-login";
import { logActivity } from "@/server/activity";
import { CiLoginError, verifyCiToken } from "@/server/ci-verify";
import { randomSecret, sha256 } from "@/server/crypto";
import { db, schema } from "@/server/db";
import { publicBaseUrl } from "@/server/git/github-app";
import { gitHttp } from "@/server/git/http";
import { newId } from "@/server/id";
import { memberAccess } from "@/server/permissions";

/** Swaps a CI job's identity token for an API token that lasts an hour. */
export async function ciLogin(trustId: string, idToken: string, ip: string | null) {
  const [trust] = await db.select().from(schema.ciTrust).where(eq(schema.ciTrust.id, trustId));
  if (!trust) throw new CiLoginError("This CI sign-in does not exist. It may have been removed.", 404);
  const claims = await verifyCiToken(idToken, { issuer: ciIssuer(trust.provider, trust.host), audience: await publicBaseUrl(), scope: trust.organizationId }, async (url) => {
    const res = await gitHttp(url, { headers: { accept: "application/json" } }, { selfHosted: !!trust.host, organizationId: trust.organizationId });
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    return JSON.parse(res.text);
  });
  const refused = ciMismatch(trust, claims);
  if (refused) throw new CiLoginError(refused, 403);
  if (!(await memberAccess(trust.organizationId, trust.userId))) throw new CiLoginError("The person who added this CI sign-in is no longer a member of the organization.", 403);

  // Pinned at the first sign-in, by one job only when two start at once.
  const repositoryId = ciRepositoryId(trust.provider, claims) as string;
  const [current] = await db
    .update(schema.ciTrust)
    .set({ repositoryId, lastUsedAt: new Date() })
    .where(and(eq(schema.ciTrust.id, trust.id), or(isNull(schema.ciTrust.repositoryId), eq(schema.ciTrust.repositoryId, repositoryId))))
    .returning({ id: schema.ciTrust.id });
  if (!current) throw new CiLoginError("This CI sign-in was removed or belongs to another repository.", 403);

  const token = `srv_${randomSecret(30)}`;
  const expiresAt = new Date(Date.now() + CI_TOKEN_MINUTES * 60_000);
  await db.insert(schema.apiToken).values({
    id: newId(),
    organizationId: trust.organizationId,
    userId: trust.userId,
    name: `${CI_PROVIDERS[trust.provider].label}: ${trust.repository}`,
    tokenHash: sha256(token),
    prefix: token.slice(0, 10),
    scopes: trust.scopes,
    projectIds: trust.projectIds,
    expiresAt,
    ciTrustId: trust.id,
  });
  const run = String((trust.provider === "github" ? claims.run_id : claims.pipeline_id) ?? "");
  await logActivity({
    userId: trust.userId,
    organizationId: trust.organizationId,
    action: "token.ci-login",
    message: `${CI_PROVIDERS[trust.provider].label} signed in for ${trust.repository} (${ciRef(trust.provider, claims).replace(/^refs\/(heads\/)?/, "")}${run ? `, run ${run}` : ""})${ip ? ` from ${ip}` : ""}`,
  });
  return { token, expiresAt };
}

/** Tokens of CI jobs go once they expired: every job makes a new one. */
export const pruneCiTokens = () => db.delete(schema.apiToken).where(and(isNotNull(schema.apiToken.ciTrustId), lt(schema.apiToken.expiresAt, new Date())));
