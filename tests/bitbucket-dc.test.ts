import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("@/server/db", () => ({ db: {}, schema: {} }));
vi.mock("@/server/settings", () => ({ getSetting: async () => "root" }));

import { commitUrl } from "@/lib/repo-url";
import { credentialOrigin, tokenConfig } from "@/server/deploy/git";
import { readAnswer, statusRequest } from "@/server/git/commit-status";
import { parsePullRequest, parsePush } from "@/server/git/events";
import { commentApi } from "@/server/git/pr-comments";
import { apiBase, bitbucketDcRepo, listRepositories, verifyGitToken } from "@/server/git/providers";
import { createHookRequest, deleteHookRequest, repoPath } from "@/server/git/repo-webhooks";

const BASE = "https://git.example.com/bitbucket";
const API = `${BASE}/rest/api/1.0`;
const SHA = "a".repeat(40);
const h = (v: Record<string, string>) => new Headers(v);
const root = { organizationId: "root" };

describe("Bitbucket Data Center", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("reads the project and repository from every clone address", () => {
    expect(apiBase("bitbucket-dc", `${BASE}/`)).toBe(API);
    for (const url of [`${BASE}/scm/shop/web.git`, "ssh://git@git.example.com:7999/shop/web.git"]) expect(bitbucketDcRepo(repoPath(url, BASE))).toBe("projects/shop/repos/web");
    expect(bitbucketDcRepo(repoPath(`${BASE}/scm/~ann/web.git`, BASE))).toBe("projects/~ann/repos/web");
    expect(() => repoPath(`${BASE}/scm/../web.git`, BASE)).toThrow();
  });

  it("sends the token to its own server only, as a Bearer", () => {
    expect(credentialOrigin({ provider: "bitbucket-dc", baseUrl: BASE })).toBe("https://git.example.com");
    expect(credentialOrigin({ provider: "bitbucket-dc", baseUrl: null })).toBeNull();
    expect(tokenConfig(`${BASE}/scm/shop/web.git`, "bitbucket-dc", "tok").GIT_CONFIG_VALUE_0).toBe("Authorization: Bearer tok");
  });

  it("checks a token and lists every page of repositories", async () => {
    const repo = (slug: string, more = {}) => ({ slug, project: { key: "SHOP" }, ...more });
    const urls: string[] = [];
    vi.stubGlobal("fetch", async (url: string) => {
      urls.push(url);
      const body = url.includes("start=100")
        ? { values: [repo("api", { public: true, defaultBranch: "develop" })], isLastPage: true }
        : { values: [repo("web"), repo("old", { archived: true })], isLastPage: false, nextPageStart: 100 };
      return new Response(JSON.stringify(body), { headers: { "x-ausername": "ann%40example.com" } });
    });
    expect(await verifyGitToken("bitbucket-dc", "tok", BASE, root)).toBe("ann@example.com");
    expect(await listRepositories("bitbucket-dc", "tok", BASE, root)).toMatchObject([
      { fullName: "SHOP/web", cloneUrl: `${BASE}/scm/shop/web.git`, defaultBranch: "main", private: true },
      { fullName: "SHOP/api", cloneUrl: `${BASE}/scm/shop/api.git`, defaultBranch: "develop", private: false },
    ]);
    expect(urls.at(-1)).toBe(`${API}/repos?limit=100&start=100`);
  });

  it("refuses an address that is not a Bitbucket server", async () => {
    vi.stubGlobal("fetch", async () => new Response("<html>"));
    await expect(verifyGitToken("bitbucket-dc", "tok", BASE, root)).rejects.toThrow("did not answer like a Bitbucket server");
    vi.stubGlobal("fetch", async () => new Response("", { status: 401 }));
    await expect(verifyGitToken("bitbucket-dc", "tok", BASE, root)).rejects.toThrow("rejected");
  });

  it("makes and removes its webhook", () => {
    const made = createHookRequest("bitbucket-dc", API, "scm/shop/web", "https://serve/x", "s3cret");
    expect(made).toMatchObject({ url: `${API}/projects/shop/repos/web/webhooks`, body: { configuration: { secret: "s3cret" }, active: true } });
    expect(deleteHookRequest("bitbucket-dc", API, "scm/shop/web", "12").url).toBe(`${API}/projects/shop/repos/web/webhooks/12`);
  });

  it("reads pushes", () => {
    const push = (change: object, more = {}) => parsePush(h({ "x-event-key": "repo:refs_changed" }), { changes: [change], ...more });
    const main = { ref: { displayId: "main", type: "BRANCH" }, toHash: SHA, type: "UPDATE" };
    expect(push(main, { toCommit: { message: "Fix [skip ci]\n", author: { name: "Ann" } } })).toMatchObject({ branch: "main", sha: SHA, author: "Ann", skip: "[skip ci]" });
    // Older versions send no commit.
    expect(push(main)).toMatchObject({ branch: "main", sha: SHA, message: null });
    expect(push({ ...main, ref: { displayId: "v1", type: "TAG" } })).toMatchObject({ branch: null });
    expect(parsePush(h({ "x-event-key": "diagnostics:ping" }), { test: true })).toBe("ping");
    expect(parsePush(h({ "x-event-key": "pr:comment:added" }), {})).toBeNull();
  });

  it("reads pull requests", () => {
    const ref = (displayId: string, key = "SHOP") => ({ displayId, latestCommit: SHA, repository: { slug: "web", project: { key } } });
    const pullRequest = { id: 4, title: "T", author: { user: { name: "ann" } }, fromRef: ref("feature/x"), toRef: ref("main") };
    const read = (event: string, body = pullRequest) => parsePullRequest(h({ "x-event-key": event }), { pullRequest: body });
    expect(read("pr:opened")).toMatchObject({ action: "deploy", pr: { number: 4, branch: "feature/x", sha: SHA, author: "ann", repository: "" } });
    expect(read("pr:from_ref_updated")?.action).toBe("deploy");
    expect(read("pr:merged")?.action).toBe("close");
    expect(read("pr:opened", { ...pullRequest, fromRef: ref("x", "~EVE") })?.action).toBe("fork");
    expect(read("pr:comment:added")).toBeNull();
  });

  it("reports builds and explains refusals", () => {
    const t = { api: API, repo: "scm/shop/web", sha: SHA, context: "Serve / web", key: "serve-1", targetUrl: null };
    expect(statusRequest("bitbucket-dc", t, { state: "cancelled", description: "x" })).toMatchObject({
      url: `${API}/projects/shop/repos/web/commits/${SHA}/builds`,
      body: { state: "CANCELLED", key: "serve-1", url: `${BASE}/projects/shop/repos/web/commits/${SHA}` },
    });
    expect(readAnswer("bitbucket-dc", { status: 400, text: '{"errors":[{"context":"url","message":"Bad url"}]}' })).toMatchObject({
      message: "Bitbucket answered HTTP 400: Bad url",
    });
  });

  it("finds its comment among the activities and edits it with its version", () => {
    const c = commentApi("bitbucket-dc", API, "scm/shop/web", 4, "m");
    const found = c.read({ values: [{ action: "OPENED" }, { action: "COMMENTED", comment: { id: 9, version: 3, text: "m hello" } }] });
    expect(found).toEqual([{ id: 9, version: 3, text: "m hello" }]);
    expect(c.payload("new", found[0])).toEqual({ text: "new", version: 3 });
    expect(c.payload("new")).toEqual({ text: "new" });
  });

  it("links to commits", () => {
    expect(commitUrl(`${BASE}/scm/shop/web.git`, SHA)).toBe(`${BASE}/projects/shop/repos/web/commits/${SHA}`);
    expect(commitUrl("https://bitbucket.org/a/b.git", SHA)).toBe(`https://bitbucket.org/a/b/commits/${SHA}`);
    expect(commitUrl("git@github.com:a/b.git", SHA)).toBe(`https://github.com/a/b/commit/${SHA}`);
  });
});
