import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { run } from "@/server/process";
import type { GitProviderType } from "@/server/db/schema";
import { gitHttp } from "./http";

export type RemoteRepo = {
  fullName: string;
  cloneUrl: string;
  defaultBranch: string;
  private: boolean;
  updatedAt: string | null;
  description: string | null;
};

export function apiBase(provider: GitProviderType, baseUrl?: string | null) {
  const base = baseUrl?.replace(/\/$/, "");
  switch (provider) {
    case "github":
      return base ? `${base}/api/v3` : "https://api.github.com";
    case "gitlab":
      return `${base ?? "https://gitlab.com"}/api/v4`;
    case "gitea":
      return `${base ?? "https://gitea.com"}/api/v1`;
    case "bitbucket":
      return "https://api.bitbucket.org/2.0";
    case "bitbucket-dc":
      return base ? `${base}/rest/api/1.0` : "";
    default:
      return "";
  }
}

/**
 * Bitbucket Data Center's API path of a repository. Its clone URLs have /scm/ before the project,
 * its SSH ones do not; a person's own repositories are in the project ~name.
 */
export function bitbucketDcRepo(path: string) {
  const [project, repo] = path.split("/").slice(-2);
  return `projects/${project}/repos/${repo}`;
}

async function getJson<T>(url: string, headers: Record<string, string>, target: GitTarget): Promise<T> {
  const res = await gitHttp(url, { headers: { accept: "application/json", ...headers } }, target);
  if (res.status === 401 || res.status === 403) throw new Error("The token was rejected. Check that it is valid and has repository access.");
  if (!res.ok) throw new Error(`Provider returned HTTP ${res.status}`);
  try {
    return JSON.parse(res.text) as T;
  } catch {
    throw new Error("The provider did not answer with JSON. Check the server URL.");
  }
}

/** The organization the call is made for: only Root may reach a git server on a private address. */
export type TokenOptions = { oauth?: boolean; group?: string | null; organizationId?: string | null };
type GitTarget = { selfHosted: boolean; organizationId: string | null | undefined };
const targetOf = (baseUrl: string | null | undefined, opts: TokenOptions): GitTarget => ({ selfHosted: !!baseUrl?.trim(), organizationId: opts.organizationId });

/** OAuth access tokens always go in a Bearer header; personal tokens use each provider's own header. */
export function authHeaders(provider: GitProviderType, token: string, opts: TokenOptions = {}): Record<string, string> {
  if (opts.oauth) return { authorization: `Bearer ${token}` };
  if (provider === "gitlab") return { "PRIVATE-TOKEN": token };
  if (provider === "gitea") return { authorization: `token ${token}` };
  return { authorization: `Bearer ${token}` };
}

/** Validate a token and return the account login. */
export async function verifyGitToken(provider: GitProviderType, token: string, baseUrl?: string | null, opts: TokenOptions = {}): Promise<string> {
  const base = apiBase(provider, baseUrl);
  const headers = authHeaders(provider, token, opts);
  const target = targetOf(baseUrl, opts);
  if (provider === "github") return (await getJson<{ login: string }>(`${base}/user`, headers, target)).login;
  if (provider === "gitlab") return (await getJson<{ username: string }>(`${base}/user`, headers, target)).username;
  if (provider === "gitea") return (await getJson<{ login: string }>(`${base}/user`, headers, target)).login;
  if (provider === "bitbucket") {
    const user = await getJson<{ username?: string; display_name: string }>(`${base}/user`, headers, target);
    return user.username ?? user.display_name;
  }
  if (provider === "bitbucket-dc") {
    if (!base) throw new Error("Enter the address of your Bitbucket server.");
    const res = await gitHttp(`${base}/repos?limit=1`, { headers: { accept: "application/json", ...headers } }, target);
    if (res.status === 401 || res.status === 403) throw new Error("The token was rejected. Check that it is valid and has repository access.");
    if (!res.ok) throw new Error(`Bitbucket answered HTTP ${res.status}. Check the server URL.`);
    let page: { values?: unknown } | null = null;
    try {
      page = JSON.parse(res.text);
    } catch {}
    if (!Array.isArray(page?.values)) throw new Error("That address did not answer like a Bitbucket server. Check the server URL.");
    // Bitbucket names the signed-in account in this header only; a proxy may drop it.
    const user = res.header("x-ausername");
    return user ? decodeURIComponent(user.replace(/%(?![0-9a-f]{2})/gi, "%25")) : "access token";
  }
  throw new Error("Unsupported provider");
}

/** Scopes a personal token needs so Serve can also manage repository webhooks. */
export const webhookScopeHelp: Record<string, string> = {
  gitlab: "Needs the api scope so Serve can add the deploy webhook.",
  gitea: "Needs write:repository so Serve can add the deploy webhook.",
  bitbucket: "Use an access token with Repositories: read and Webhooks: read and write.",
  "bitbucket-dc": "Use an HTTP access token with repository admin permission, so Serve can add the deploy webhook.",
  github: "Needs repo and admin:repo_hook so Serve can add the deploy webhook.",
};

/** A warning when a token visibly lacks the webhook scope (GitHub and GitLab report scopes). */
export async function tokenScopeWarning(provider: GitProviderType, token: string, baseUrl?: string | null, opts: TokenOptions = {}): Promise<string | null> {
  const base = apiBase(provider, baseUrl);
  const target = targetOf(baseUrl, opts);
  try {
    if (provider === "github") {
      const res = await gitHttp(`${base}/user`, { headers: authHeaders(provider, token), timeoutMs: 10_000 }, target);
      const scopes = res.header("x-oauth-scopes");
      // Fine-grained tokens send no scope header; their permissions cannot be read here.
      if (scopes !== null && !/admin:repo_hook|write:repo_hook/.test(scopes)) return webhookScopeHelp.github;
    }
    if (provider === "gitlab") {
      const res = await gitHttp(`${base}/personal_access_tokens/self`, { headers: authHeaders(provider, token), timeoutMs: 10_000 }, target);
      if (res.ok) {
        const { scopes } = JSON.parse(res.text) as { scopes?: string[] };
        if (scopes && !scopes.includes("api")) return webhookScopeHelp.gitlab;
      }
    }
  } catch {
    // Informational only.
  }
  return null;
}

export async function listRepositories(provider: GitProviderType, token: string, baseUrl?: string | null, opts: TokenOptions = {}): Promise<RemoteRepo[]> {
  const base = apiBase(provider, baseUrl);
  const headers = authHeaders(provider, token, opts);
  const target = targetOf(baseUrl, opts);
  if (provider === "github") {
    const out: RemoteRepo[] = [];
    for (let page = 1; page <= 5; page++) {
      const repos = await getJson<{ full_name: string; clone_url: string; default_branch: string; private: boolean; pushed_at: string | null; description: string | null }[]>(
        `${base}/user/repos?per_page=100&sort=pushed&page=${page}&affiliation=owner,collaborator,organization_member`,
        headers,
        target,
      );
      out.push(
        ...repos.map((r) => ({
          fullName: r.full_name,
          cloneUrl: r.clone_url,
          defaultBranch: r.default_branch,
          private: r.private,
          updatedAt: r.pushed_at,
          description: r.description,
        })),
      );
      if (repos.length < 100) break;
    }
    return out;
  }
  if (provider === "gitlab") {
    const repos = await getJson<
      { path_with_namespace: string; http_url_to_repo: string; default_branch: string; visibility: string; last_activity_at: string; description: string | null }[]
    >(
      opts.group
        ? `${base}/groups/${encodeURIComponent(opts.group)}/projects?include_subgroups=true&per_page=100&order_by=last_activity_at`
        : `${base}/projects?membership=true&per_page=100&order_by=last_activity_at`,
      headers,
      target,
    );
    return repos.map((r) => ({
      fullName: r.path_with_namespace,
      cloneUrl: r.http_url_to_repo,
      defaultBranch: r.default_branch ?? "main",
      private: r.visibility !== "public",
      updatedAt: r.last_activity_at,
      description: r.description,
    }));
  }
  if (provider === "gitea") {
    const repos = await getJson<{ full_name: string; clone_url: string; default_branch: string; private: boolean; updated_at: string; description: string }[]>(
      `${base}/user/repos?limit=100`,
      headers,
      target,
    );
    return repos.map((r) => ({
      fullName: r.full_name,
      cloneUrl: r.clone_url,
      defaultBranch: r.default_branch,
      private: r.private,
      updatedAt: r.updated_at,
      description: r.description || null,
    }));
  }
  if (provider === "bitbucket") {
    const res = await getJson<{
      values: {
        full_name: string;
        links: { clone: { name: string; href: string }[] };
        mainbranch?: { name: string };
        is_private: boolean;
        updated_on: string;
        description: string;
      }[];
    }>(`${base}/repositories?role=member&pagelen=100&sort=-updated_on`, headers, target);
    return res.values.map((r) => ({
      fullName: r.full_name,
      cloneUrl: r.links.clone.find((c) => c.name === "https")?.href.replace(/\/\/[^@]+@/, "//") ?? "",
      defaultBranch: r.mainbranch?.name ?? "main",
      private: r.is_private,
      updatedAt: r.updated_on,
      description: r.description || null,
    }));
  }
  if (provider === "bitbucket-dc") {
    type Page = {
      values: { slug: string; project: { key: string }; public?: boolean; archived?: boolean; description?: string; defaultBranch?: string }[];
      isLastPage?: boolean;
      nextPageStart?: number | null;
    };
    const web = baseUrl?.trim().replace(/\/$/, "");
    const out: RemoteRepo[] = [];
    let start = 0;
    for (let page = 0; page < 20; page++) {
      const res = await getJson<Page>(`${base}/repos?limit=100&start=${start}`, headers, target);
      for (const r of res.values) {
        if (r.archived) continue;
        out.push({
          fullName: `${r.project.key}/${r.slug}`,
          // Built from the address Serve reaches: the server's own links may name another one.
          cloneUrl: `${web}/scm/${r.project.key.toLowerCase()}/${r.slug}.git`,
          defaultBranch: r.defaultBranch?.replace(/^refs\/heads\//, "") || "main",
          private: !r.public,
          updatedAt: null,
          description: r.description || null,
        });
      }
      if (res.isLastPage !== false || !res.nextPageStart) break;
      start = res.nextPageStart;
    }
    return out;
  }
  return [];
}

/** Generate an ed25519 deploy key pair in OpenSSH format. */
export async function generateSshKey(comment: string) {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), "serve-key-"));
  try {
    const file = path.join(dir, "id");
    await run("ssh-keygen", ["-t", "ed25519", "-N", "", "-C", comment, "-f", file, "-q"]);
    return {
      privateKey: await fs.readFile(file, "utf8"),
      publicKey: (await fs.readFile(`${file}.pub`, "utf8")).trim(),
    };
  } finally {
    await fs.rm(dir, { recursive: true, force: true });
  }
}
