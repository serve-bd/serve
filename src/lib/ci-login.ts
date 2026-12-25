/*
 * CI sign-in without a saved token: GitHub Actions and GitLab CI sign a short-lived identity token
 * (OIDC) that says which repository and branch a job runs for. Serve checks the signature and hands
 * out an API token that lasts an hour. Nothing secret is stored in the repository.
 */

export type CiProvider = "github" | "gitlab";
export const CI_PROVIDERS: Record<CiProvider, { label: string; host: string }> = {
  github: { label: "GitHub Actions", host: "github.com" },
  gitlab: { label: "GitLab CI", host: "gitlab.com" },
};

/** How long a token handed to a job lasts. */
export const CI_TOKEN_MINUTES = 60;

/** Who signs a provider's identity tokens. `host` is set for a self-hosted server. */
export function ciIssuer(provider: CiProvider, host: string | null) {
  if (provider === "gitlab") return `https://${host ?? "gitlab.com"}`;
  return host ? `https://${host}/_services/token` : "https://token.actions.githubusercontent.com";
}

/** "https://github.com/acme/web.git", "git@github.com:acme/web.git" and "acme/web" are all acme/web. */
export function ciRepository(input: string) {
  return input
    .trim()
    .replace(/^[a-z][a-z0-9+.-]*:\/\/[^/]+\//i, "")
    .replace(/^[^/@\s]+@[^:/\s]+:/, "")
    .replace(/^\/+|\/+$/g, "")
    .replace(/\.git$/i, "");
}

const glob = (pattern: string) => new RegExp(`^${pattern.replace(/[.+?^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*")}$`);

/** The full Git ref a job runs for: refs/heads/main, refs/tags/v1, refs/pull/3/merge. */
export function ciRef(provider: CiProvider, claims: Record<string, unknown>) {
  const ref = String(claims.ref ?? "");
  if (provider === "github") return ref;
  // A merge request's job carries the name of its source branch, which anyone who opens one chooses.
  if (claims.pipeline_source === "merge_request_event") return `refs/merge-requests/${ref}`;
  return `refs/${claims.ref_type === "tag" ? "tags" : "heads"}/${ref}`;
}

export type CiRule = {
  provider: CiProvider;
  repository: string;
  /** Pinned at the first sign-in: a deleted repository made again by someone else is not the same one. */
  repositoryId: string | null;
  /** A branch, or a full ref such as refs/tags/v*; * matches anything. Null: any. */
  branch: string | null;
  environment: string | null;
};

/** Why a job with these (verified) claims may not sign in, or null. */
export function ciMismatch(rule: CiRule, claims: Record<string, unknown>): string | null {
  const repository = String((rule.provider === "github" ? claims.repository : claims.project_path) ?? "");
  if (!repository || repository.toLowerCase() !== rule.repository.toLowerCase()) return `This job runs in ${repository || "an unknown repository"}, not in ${rule.repository}.`;
  const id = ciRepositoryId(rule.provider, claims);
  if (!id) return "The identity token does not name its repository's id.";
  if (rule.repositoryId && rule.repositoryId !== id)
    return `${rule.repository} is not the repository that signed in before: it was deleted and made again. Remove this CI sign-in in Serve and add it again.`;
  if (rule.branch) {
    const ref = ciRef(rule.provider, claims);
    const wanted = rule.branch.startsWith("refs/") ? rule.branch : `refs/heads/${rule.branch}`;
    if (!glob(wanted).test(ref)) return `This job runs for ${ref || "an unknown branch"}, and only ${rule.branch} may sign in.`;
  }
  if (rule.environment && claims.environment !== rule.environment)
    return `This job runs in ${claims.environment ? `the environment ${String(claims.environment)}` : "no environment"}, and only ${rule.environment} may sign in.`;
  return null;
}

export const ciRepositoryId = (provider: CiProvider, claims: Record<string, unknown>) => String((provider === "github" ? claims.repository_id : claims.project_id) ?? "") || null;

/** What to paste in the repository. */
export function ciWorkflow(t: { id: string; provider: CiProvider; branch: string | null; environment: string | null }, baseUrl: string) {
  const url = `${baseUrl}/api/ci/login/${t.id}`;
  if (t.provider === "gitlab")
    return `deploy:
${t.environment ? `  environment: ${JSON.stringify(t.environment)}\n` : ""}  id_tokens:
    SERVE_ID_TOKEN:
      aud: ${baseUrl}
  script:
    - curl -fsSL https://serve.bd/cli.sh | sh
    - export SERVE_URL=${baseUrl}
    - SERVE_TOKEN=$(curl -sS --fail-with-body -X POST -H "Authorization: Bearer $SERVE_ID_TOKEN" ${url}) || { echo "$SERVE_TOKEN"; exit 1; }
    - export SERVE_TOKEN
    - serve deploy --service my-app
`;
  const tag = t.branch?.startsWith("refs/tags/");
  const on = t.branch ? `on:\n  push:\n    ${tag ? "tags" : "branches"}: [${JSON.stringify(t.branch.replace(/^refs\/(heads|tags)\//, ""))}]` : "on: push";
  return `${on}
jobs:
  deploy:
    runs-on: ubuntu-latest
${t.environment ? `    environment: ${JSON.stringify(t.environment)}\n` : ""}    permissions:
      contents: read
      id-token: write
    steps:
      - uses: actions/checkout@v4
      - name: Sign in to Serve
        run: |
          id=$(curl -fsS -H "Authorization: Bearer $ACTIONS_ID_TOKEN_REQUEST_TOKEN" "$ACTIONS_ID_TOKEN_REQUEST_URL&audience=${baseUrl}" | jq -r .value)
          token=$(curl -sS --fail-with-body -X POST -H "Authorization: Bearer $id" ${url}) || { echo "$token"; exit 1; }
          echo "::add-mask::$token"
          echo "SERVE_TOKEN=$token" >> "$GITHUB_ENV"
          echo "SERVE_URL=${baseUrl}" >> "$GITHUB_ENV"
          curl -fsSL https://serve.bd/cli.sh | sh
      - run: serve deploy --service my-app
`;
}
