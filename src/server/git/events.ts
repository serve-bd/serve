import { eq } from "drizzle-orm";
import { SERVE_CONFIG_FILE } from "@/lib/serve-config";
import { UserError } from "@/server/action";
import { db, schema } from "@/server/db";
import { queueDeployment, recordSkipped } from "@/server/services/create";
import { commentOnPullRequest, deployPreview, removePreview, type PullRequest } from "@/server/services/previews";
import { matchesWatchPaths } from "@/server/deploy/options";

type Service = typeof schema.service.$inferSelect;

export type PushInfo = {
  branch: string | null;
  sha: string | null;
  message: string | null;
  author: string | null;
  /** Files changed by the pushed commits; null when the provider does not send them. */
  files?: string[] | null;
  /** The skip marker the head commit's message holds, like [skip ci]. */
  skip?: string | null;
};

/** Markers in a commit message or pull request title that skip its deploy, as CI services read them. */
const SKIP_MARKER = /\[(?:skip ci|ci skip|no ci|skip cd|cd skip|skip deploy|deploy skip)\]/i;

/** The skip marker a commit message or pull request title holds (like [skip ci]), or null. */
export function skipMarker(text: string | null | undefined) {
  return text?.match(SKIP_MARKER)?.[0] ?? null;
}

/** Changed files from GitHub, Gitea and GitLab push payloads (commits[].added/modified/removed). */
function changedFiles(body: Record<string, unknown>): string[] | null {
  const commits = body.commits as { added?: string[]; modified?: string[]; removed?: string[] }[] | undefined;
  if (!Array.isArray(commits) || !commits.length) return null;
  const files = new Set<string>();
  let known = false;
  for (const c of commits) {
    for (const list of [c.added, c.modified, c.removed]) {
      if (!Array.isArray(list)) continue;
      known = true;
      for (const f of list) files.add(f);
    }
  }
  // GitHub caps commits at 20 per payload; beyond that the list is incomplete, so deploy.
  if (!known || commits.length >= 20) return null;
  return [...files];
}

export type PrEvent = { action: "deploy" | "close" | "fork"; pr: PullRequest };

export function parsePullRequest(headers: Headers, body: Record<string, unknown>): PrEvent | null {
  const ghEvent = headers.get("x-github-event") ?? headers.get("x-gitea-event");
  if (ghEvent === "pull_request") {
    const action = String(body.action ?? "");
    const pr = body.pull_request as {
      number: number;
      title: string;
      head: { ref: string; sha: string; repo?: { clone_url?: string; full_name?: string } };
      base?: { repo?: { full_name?: string } };
      user?: { login?: string };
    };
    const repo = body.repository as { full_name?: string } | undefined;
    if (!pr) return null;
    const info: PullRequest = {
      number: pr.number ?? (body.number as number),
      branch: pr.head.ref,
      repository: pr.head.repo?.clone_url ?? "",
      title: pr.title,
      sha: pr.head.sha,
      author: pr.user?.login ?? null,
      fullName: repo?.full_name ?? null,
    };
    // Pull requests from forks would run untrusted code with this service's variables.
    const fromFork = !!pr.head.repo?.full_name && !!pr.base?.repo?.full_name && pr.head.repo.full_name !== pr.base.repo.full_name;
    if (action === "closed") return { action: "close", pr: info };
    if (fromFork) return { action: "fork", pr: info };
    if (["opened", "reopened", "synchronize", "synchronized", "ready_for_review"].includes(action)) return { action: "deploy", pr: info };
    return null;
  }
  const bbEvent = headers.get("x-event-key");
  if (bbEvent?.startsWith("pullrequest:")) {
    const pr = body.pullrequest as {
      id: number;
      title: string;
      author?: { display_name?: string; nickname?: string };
      source: { branch: { name: string }; commit?: { hash?: string }; repository?: { full_name?: string } };
      destination?: { repository?: { full_name?: string } };
    };
    if (!pr?.source?.branch) return null;
    const sourceRepo = pr.source.repository?.full_name;
    const info: PullRequest = {
      number: pr.id,
      branch: pr.source.branch.name,
      repository: sourceRepo ? `https://bitbucket.org/${sourceRepo}.git` : "",
      title: pr.title,
      sha: pr.source.commit?.hash ?? null,
      author: pr.author?.nickname ?? pr.author?.display_name ?? null,
      fullName: pr.destination?.repository?.full_name ?? null,
    };
    if (bbEvent === "pullrequest:fulfilled" || bbEvent === "pullrequest:rejected") return { action: "close", pr: info };
    if (sourceRepo && pr.destination?.repository?.full_name && sourceRepo !== pr.destination.repository.full_name) return { action: "fork", pr: info };
    if (bbEvent === "pullrequest:created" || bbEvent === "pullrequest:updated") return { action: "deploy", pr: info };
    return null;
  }
  // Bitbucket Data Center has its own names for everything.
  if (bbEvent?.startsWith("pr:")) {
    type Ref = { displayId: string; latestCommit?: string; repository?: { slug?: string; project?: { key?: string } } };
    const pr = body.pullRequest as { id: number; title: string; author?: { user?: { name?: string } }; fromRef?: Ref; toRef?: Ref } | undefined;
    if (!pr?.fromRef?.displayId) return null;
    const repoOf = (ref?: Ref) => `${ref?.repository?.project?.key}/${ref?.repository?.slug}`;
    const info: PullRequest = {
      number: pr.id,
      branch: pr.fromRef.displayId,
      // Always the app's own repository: forks are not deployed.
      repository: "",
      title: pr.title,
      sha: pr.fromRef.latestCommit ?? null,
      author: pr.author?.user?.name ?? null,
    };
    if (["pr:merged", "pr:declined", "pr:deleted"].includes(bbEvent)) return { action: "close", pr: info };
    if (repoOf(pr.fromRef) !== repoOf(pr.toRef)) return { action: "fork", pr: info };
    if (bbEvent === "pr:opened" || bbEvent === "pr:from_ref_updated") return { action: "deploy", pr: info };
    return null;
  }
  if (headers.get("x-gitlab-event") === "Merge Request Hook") {
    const mr = body.object_attributes as {
      iid: number;
      action?: string;
      state?: string;
      title: string;
      source_branch: string;
      last_commit?: { id: string };
      source?: { git_http_url?: string };
      source_project_id?: number;
      target_project_id?: number;
    };
    if (!mr) return null;
    const info: PullRequest = {
      number: mr.iid,
      branch: mr.source_branch,
      repository: mr.source?.git_http_url ?? "",
      title: mr.title,
      sha: mr.last_commit?.id ?? null,
      author: null,
    };
    if (["close", "merge"].includes(mr.action ?? "")) return { action: "close", pr: info };
    if (mr.source_project_id && mr.target_project_id && mr.source_project_id !== mr.target_project_id) return { action: "fork", pr: info };
    if (["open", "reopen", "update"].includes(mr.action ?? "")) return { action: "deploy", pr: info };
  }
  return null;
}

export function parsePush(headers: Headers, body: Record<string, unknown>): PushInfo | "ping" | null {
  const ghEvent = headers.get("x-github-event") ?? headers.get("x-gitea-event") ?? headers.get("x-gogs-event");
  if (ghEvent === "ping") return "ping";
  const glEvent = headers.get("x-gitlab-event");
  const bbEvent = headers.get("x-event-key");
  if (ghEvent && ghEvent !== "push") return null;
  if (glEvent && glEvent !== "Push Hook") return null;
  if (bbEvent) {
    if (bbEvent === "diagnostics:ping") return "ping";
    if (bbEvent === "repo:refs_changed") {
      // Data Center sends one delivery per changed branch. toCommit is missing on older versions.
      const change = (body.changes as { ref?: { displayId?: string; type?: string }; toHash?: string }[] | undefined)?.[0];
      const commit = body.toCommit as { message?: string; author?: { name?: string } } | undefined;
      return {
        branch: change?.ref?.type === "BRANCH" ? (change.ref.displayId ?? null) : null,
        sha: change?.toHash ?? null,
        message: commit?.message?.trim() ?? null,
        author: commit?.author?.name ?? null,
        skip: skipMarker(commit?.message),
      };
    }
    if (bbEvent !== "repo:push") return null;
    const change = ((body.push as { changes?: unknown[] })?.changes?.[0] ?? {}) as {
      new?: { name?: string; target?: { hash?: string; message?: string; author?: { raw?: string } } };
    };
    return {
      branch: change.new?.name ?? null,
      sha: change.new?.target?.hash ?? null,
      message: change.new?.target?.message?.trim() ?? null,
      author: change.new?.target?.author?.raw ?? null,
      skip: skipMarker(change.new?.target?.message),
    };
  }
  const ref = typeof body.ref === "string" ? body.ref : "";
  const branch = ref.startsWith("refs/heads/") ? ref.slice(11) : null;
  if (glEvent) {
    const commits = (body.commits as { id: string; message: string; author?: { name?: string } }[]) ?? [];
    const last = commits.at(-1);
    return {
      branch,
      sha: (body.checkout_sha as string) ?? last?.id ?? null,
      message: last?.message?.trim() ?? null,
      author: last?.author?.name ?? (body.user_name as string) ?? null,
      files: changedFiles(body),
      skip: skipMarker(last?.message),
    };
  }
  const head = body.head_commit as { id?: string; message?: string; author?: { name?: string } } | undefined;
  return {
    branch,
    sha: head?.id ?? (body.after as string) ?? null,
    message: head?.message?.split("\n")[0] ?? null,
    author: head?.author?.name ?? null,
    files: changedFiles(body),
    // The whole message: the marker may sit in the commit's body.
    skip: skipMarker(head?.message),
  };
}

export type EventResult = Record<string, unknown>;

/** Apply a pull request event to a service with preview deployments. */
export async function applyPullRequest(service: Service, event: PrEvent): Promise<EventResult> {
  // Also with previews turned off since: a preview made before would otherwise outlive its pull request.
  if (event.action === "close" && service.type === "app" && !service.parentServiceId) return { removed: await removePreview(service, event.pr.number) };
  if (!service.previewsEnabled || service.type !== "app" || service.parentServiceId) return { skipped: "Preview deployments are off" };
  if (event.action === "fork") return { skipped: "Pull requests from forks are not deployed" };
  const marker = skipMarker(event.pr.title);
  if (marker) return { skipped: `The pull request title has ${marker}` };
  let result: Awaited<ReturnType<typeof deployPreview>>;
  try {
    result = await deployPreview(service, event.pr);
  } catch (e) {
    // A full organization limit skips the preview with its reason instead of failing the webhook.
    if (e instanceof UserError) return { skipped: e.message };
    throw e;
  }
  if (result) {
    const domains = await db.select().from(schema.domain).where(eq(schema.domain.serviceId, result.preview.id));
    // The URL template's address once it has one, over the generated one.
    const domain = domains.find((d) => !d.generated) ?? domains[0];
    const url = domain ? `${domain.https ? "https" : "http"}://${domain.hostname}` : null;
    void commentOnPullRequest(service, event.pr, { url, dnsProblem: result.dnsProblem });
  }
  return { previewServiceId: result?.preview.id, deploymentId: result?.deploymentId };
}

/** Apply a push event: deploy when the branch matches and auto deploy is on. */
export async function applyPush(service: Service, push: PushInfo): Promise<EventResult> {
  if (!service.autoDeploy) return { skipped: "Auto deploy is off" };
  if (service.source?.type !== "git") return { skipped: "Service does not deploy from git" };
  // Tag pushes and branch deletions carry no branch (or no new commit): nothing to deploy.
  if (!push.branch) return { skipped: "Not a branch push (a tag or a deleted branch)" };
  if (!push.sha || /^0+$/.test(push.sha)) return { skipped: `Branch ${push.branch} was deleted` };
  if (push.branch !== service.source.branch) {
    return { skipped: `Push to ${push.branch}, service tracks ${service.source.branch}` };
  }
  // A push that changes the app's serve.json deploys whatever the watch paths say: the file may
  // be what changes them.
  const configPaths = [service.configFile?.path, SERVE_CONFIG_FILE, `${(service.build?.rootDir ?? "/").replace(/^\/+|\/+$/g, "")}/${SERVE_CONFIG_FILE}`.replace(/^\//, "")];
  const touchesConfig = !!push.files?.some((f) => configPaths.includes(f.replace(/^\//, "")));
  if (!touchesConfig && !matchesWatchPaths(push.files ?? null, service.build?.watchPaths)) {
    return { skipped: "No changed file matches the watch paths" };
  }
  if (push.skip) {
    // Left in the deployments list, so a push that did not deploy is not a mystery. No commit
    // status: GitHub, Gitea and Forgejo have no "skipped" and would show the commit as failed.
    const id = await recordSkipped(
      service.id,
      "webhook",
      `The commit message has ${push.skip}`,
      { commitSha: push.sha, commitMessage: push.message, branch: push.branch },
      { report: false },
    );
    return { skipped: `The commit message has ${push.skip}`, deploymentId: id };
  }
  const id = await queueDeployment(service.id, "webhook", { commitSha: push.sha, commitMessage: push.message, branch: push.branch });
  // Only shown in the list: failing here must not fail a delivery whose deploy is already queued.
  if (push.author)
    await db
      .update(schema.deployment)
      .set({ commitAuthor: push.author })
      .where(eq(schema.deployment.id, id))
      .catch(() => {});
  return { deploymentId: id };
}
