import { and, desc, eq, inArray, isNotNull, ne } from "drizzle-orm";
import { db, schema } from "@/server/db";
import type { DeploymentStatus } from "@/server/db/schema";
import { BLOCK_MS, blockedFor, CommitStatusRetry, commitStatusFor, defaultDeps, loadContext, SHA, sendAs, type StatusRequest, saveBlock, statusProvider } from "./commit-status";
import { apiBase } from "./providers";

/**
 * GitHub Deployments, for services that turned them on: each deployment is a deployment of its
 * commit on GitHub too, in an environment per service, with a link to the running app. Only GitHub
 * has these. Reported by the same jobs as commit statuses, and as harmless when GitHub refuses.
 */

type Credential = typeof schema.gitCredential.$inferSelect;
type GithubState = "pending" | "queued" | "in_progress" | "success" | "failure" | "inactive";

/** Refusals of deployments are remembered next to those of commit statuses, and forgotten with them. */
export const deploymentsBlock = (credentialId: string) => `${credentialId}:deployments`;

export function githubState(status: DeploymentStatus): GithubState {
  if (status === "waiting") return "pending";
  if (status === "queued") return "queued";
  if (status === "building" || status === "deploying") return "in_progress";
  if (status === "success") return "success";
  // Never went live: cancelled, or a newer commit took its place.
  return status === "failed" ? "failure" : "inactive";
}

/** "web / production", "web / preview": services on one repository each keep their own. */
export const environmentName = (s: { name: string; preview: boolean; environment: string | null }) => `${s.name} / ${s.preview ? "preview" : (s.environment ?? "production")}`;

export function createRequest(api: string, repo: string, sha: string, s: { name: string; preview: boolean; environment: string | null }, product: string): StatusRequest {
  return {
    method: "POST",
    url: `${api}/repos/${repo}/deployments`,
    body: {
      ref: sha,
      environment: environmentName(s),
      description: `Deployed by ${product}`,
      // Serve decides what to deploy: never merge the default branch in, never wait for other checks.
      auto_merge: false,
      required_contexts: [],
      transient_environment: s.preview,
      production_environment: !s.preview && (s.environment ?? "production") === "production",
    },
  };
}

export function stateRequest(
  api: string,
  repo: string,
  id: string,
  state: GithubState,
  info: { description?: string; logUrl?: string | null; appUrl?: string | null } = {},
): StatusRequest {
  return {
    method: "POST",
    url: `${api}/repos/${repo}/deployments/${id}/statuses`,
    body: {
      state,
      // Previews of several pull requests share one environment: Serve itself says which one ended.
      auto_inactive: false,
      ...(info.description ? { description: info.description } : {}),
      ...(info.logUrl ? { log_url: info.logUrl } : {}),
      ...(info.appUrl && state === "success" ? { environment_url: info.appUrl } : {}),
    },
  };
}

const hint = (provider: Credential["provider"]) =>
  provider === "github-app"
    ? "GitHub refused the deployment: the app needs the Deployments permission (read and write). Add it in the app's settings on GitHub, then accept it."
    : "GitHub refused the deployment: the token needs the repo_deployment scope (Deployments: read and write for a fine-grained token).";

async function appUrl(serviceId: string) {
  const domains = await db.select().from(schema.domain).where(eq(schema.domain.serviceId, serviceId)).orderBy(schema.domain.createdAt);
  const d = domains.find((d) => !d.redirectTo && !d.hostname.startsWith("*"));
  return d ? `${d.https ? "https" : "http"}://${d.hostname}` : null;
}

export async function reportGithubDeployment(deploymentId: string, expected?: DeploymentStatus, opts: { last?: boolean } = {}) {
  const ctx = await loadContext(deploymentId);
  if (!ctx) return;
  const { deployment: dep, service, credential: cred } = ctx;
  const source = service.source as { type?: string; repository?: string } | null;
  if (!service.githubDeployments || !cred || statusProvider(cred.provider) !== "github" || source?.type !== "git" || !source.repository) return;
  // An upload may hold changes that were never pushed.
  if ((expected && dep.status !== expected) || dep.upload || !dep.commitSha || !SHA.test(dep.commitSha)) return;
  // Ended before GitHub heard of it (a newer commit took its place): nothing to show there.
  const state = githubState(dep.status);
  if (!dep.githubDeploymentId && state === "inactive") return;
  if (await blockedFor(deploymentsBlock(cred.id))) return;

  const { repoPath } = await import("./repo-webhooks");
  const repo = repoPath(source.repository, cred.baseUrl);
  const api = apiBase("github", cred.baseUrl);
  const send = async (req: StatusRequest) => {
    const res = await sendAs(cred, req, defaultDeps);
    if (res.ok) return res.text;
    if (res.permission) await saveBlock(deploymentsBlock(cred.id), { message: hint(cred.provider), until: Date.now() + BLOCK_MS });
    else if (res.retry && !opts.last) throw new CommitStatusRetry(res.message);
    else console.error(`[github-deployments] ${dep.id}: ${res.message}`);
    return null;
  };

  let id = dep.githubDeploymentId;
  if (!id) {
    const text = await send(createRequest(api, repo, dep.commitSha.toLowerCase(), service, await defaultDeps.product()));
    if (text === null) return;
    const made = (JSON.parse(text) as { id?: number }).id;
    if (!made) return;
    id = String(made);
    await db.update(schema.deployment).set({ githubDeploymentId: id }).where(eq(schema.deployment.id, dep.id));
  }
  const base = await defaultDeps.baseUrl();
  const sent = await send(
    stateRequest(api, repo, id, state, {
      description: commitStatusFor(dep).description,
      logUrl: base ? `${base}/projects/${service.projectId}/services/${service.id}/deployments/${dep.id}` : null,
      appUrl: await appUrl(service.id),
    }),
  );
  if (sent === null || state !== "success") return;
  // The one it replaced is not live any more. GitHub does not do this for production environments.
  const [before] = await db
    .select({ id: schema.deployment.githubDeploymentId })
    .from(schema.deployment)
    .where(
      and(eq(schema.deployment.serviceId, service.id), eq(schema.deployment.status, "success"), isNotNull(schema.deployment.githubDeploymentId), ne(schema.deployment.id, dep.id)),
    )
    .orderBy(desc(schema.deployment.createdAt))
    .limit(1);
  if (before?.id) await send(stateRequest(api, repo, before.id, "inactive"));
}

/** Before services are deleted (a closed preview): what they had live on GitHub is not any more. */
export async function queueInactive(services: (typeof schema.service.$inferSelect)[]) {
  if (!services.length) return;
  const live = await db
    .selectDistinctOn([schema.deployment.serviceId], { serviceId: schema.deployment.serviceId, id: schema.deployment.githubDeploymentId })
    .from(schema.deployment)
    .where(
      and(
        inArray(
          schema.deployment.serviceId,
          services.map((s) => s.id),
        ),
        // Not simply the newest: after a failed deploy the one before it is still live.
        eq(schema.deployment.status, "success"),
        isNotNull(schema.deployment.githubDeploymentId),
      ),
    )
    .orderBy(schema.deployment.serviceId, desc(schema.deployment.createdAt));
  const { enqueue } = await import("@/server/queue");
  for (const d of live) {
    const source = services.find((s) => s.id === d.serviceId)?.source;
    if (source?.type === "git" && source.credentialId && d.id)
      // After the service's other reports, so none of them makes it active again.
      await enqueue(
        "github.inactive",
        { credentialId: source.credentialId, repository: source.repository, id: d.id },
        { concurrencyKey: `commit-status:${d.serviceId}`, maxAttempts: 3 },
      );
  }
}

export async function markInactive(q: { credentialId: string; repository: string; id: string }, opts: { last?: boolean }) {
  const [cred] = await db.select().from(schema.gitCredential).where(eq(schema.gitCredential.id, q.credentialId));
  if (!cred || (await blockedFor(deploymentsBlock(cred.id)))) return;
  const { repoPath } = await import("./repo-webhooks");
  const res = await sendAs(cred, stateRequest(apiBase("github", cred.baseUrl), repoPath(q.repository, cred.baseUrl), q.id, "inactive"), defaultDeps);
  if (!res.ok && res.retry && !opts.last) throw new CommitStatusRetry(res.message);
}
