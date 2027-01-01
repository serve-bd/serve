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

/** "https://github.com/acme/web.git", "git@github.com:acme/web.git" and "acme/web" are all acme/web. */
export function ciRepository(input: string) {
  return input
    .trim()
    .replace(/^[a-z][a-z0-9+.-]*:\/\/[^/]+\//i, "")
    .replace(/^[^/@\s]+@[^:/\s]+:/, "")
    .replace(/^\/+|\/+$/g, "")
    .replace(/\.git$/i, "");
}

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
