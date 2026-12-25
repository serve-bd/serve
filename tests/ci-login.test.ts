import { exportJWK, generateKeyPair, type JWTPayload, SignJWT } from "jose";
import { beforeAll, describe, expect, it, vi } from "vitest";
import { type CiRule, ciIssuer, ciMismatch, ciRepository, ciWorkflow } from "@/lib/ci-login";
import { verifyCiToken } from "@/server/ci-verify";

const ISS = "https://token.actions.githubusercontent.com";
const AUD = "https://serve.example.com";
let keys: Awaited<ReturnType<typeof generateKeyPair>>;
let other: typeof keys;
beforeAll(async () => {
  keys = await generateKeyPair("RS256");
  other = await generateKeyPair("RS256");
});

const sign = (claims: JWTPayload = {}, o: { key?: CryptoKey | Uint8Array; alg?: string; kid?: string; exp?: string; aud?: string; iss?: string } = {}) =>
  new SignJWT(claims)
    .setProtectedHeader({ alg: o.alg ?? "RS256", kid: o.kid ?? "k1" })
    .setIssuer(o.iss ?? ISS)
    .setAudience(o.aud ?? AUD)
    .setIssuedAt()
    .setExpirationTime(o.exp ?? "5m")
    .sign(o.key ?? keys.privateKey);

let n = 0;
/** Each call its own scope, so the key cache of one test does not answer for the next. */
async function verify(token: string, over: { issuer?: string; config?: object; kid?: string } = {}) {
  const jwk = { ...(await exportJWK(keys.publicKey)), kid: over.kid ?? "k1", alg: "RS256" };
  const fetchJson = vi.fn(async (url: string) => (url.endsWith("/openid-configuration") ? { issuer: ISS, jwks_uri: `${ISS}/jwks`, ...over.config } : { keys: [jwk] }));
  return verifyCiToken(token, { issuer: over.issuer ?? ISS, audience: AUD, scope: `org${n++}` }, fetchJson);
}

describe("identity tokens", () => {
  it("takes one signed by the issuer for this Serve", async () => {
    expect(await verify(await sign({ repository: "acme/web" }))).toMatchObject({ repository: "acme/web" });
  });
  it("refuses another key, a shared secret, another audience or issuer, and an old one", async () => {
    await expect(verify(await sign({}, { key: other.privateKey }))).rejects.toThrow("not valid");
    await expect(verify(await sign({}, { key: new Uint8Array(32), alg: "HS256" }))).rejects.toThrow("not valid");
    await expect(verify(await sign({}, { aud: "https://other.example.com" }))).rejects.toThrow(`audience ${AUD}`);
    await expect(verify(await sign({}, { iss: "https://gitlab.com" }))).rejects.toThrow("not from");
    await expect(verify(await sign({}, { exp: "-5m" }))).rejects.toThrow("expired");
    await expect(verify("rubbish")).rejects.toThrow("not valid");
    await expect(verify(await sign({}, { kid: "unknown" }))).rejects.toThrow("not valid");
  });
  it("refuses keys kept on another server, and an issuer that names itself differently", async () => {
    const token = await sign();
    await expect(verify(token, { config: { jwks_uri: "https://evil.example.com/jwks" } })).rejects.toThrow("another server");
    await expect(verify(token, { config: { issuer: "https://evil.example.com" } })).rejects.toThrow("names itself");
  });
});

describe("which jobs may sign in", () => {
  const rule: CiRule = { provider: "github", repository: "acme/web", repositoryId: null, branch: "main", environment: null };
  const job = { repository: "acme/web", repository_id: "42", ref: "refs/heads/main" };
  it("goes by repository, branch and environment", () => {
    expect(ciMismatch(rule, job)).toBeNull();
    expect(ciMismatch(rule, { ...job, repository: "Acme/Web" })).toBeNull();
    expect(ciMismatch(rule, { ...job, repository: "acme/web2" })).toContain("acme/web2");
    expect(ciMismatch(rule, {})).toContain("unknown repository");
    expect(ciMismatch(rule, { ...job, ref: "refs/pull/3/merge" })).toContain("refs/pull/3/merge");
    expect(ciMismatch(rule, { ...job, ref: "refs/tags/main" })).toContain("only main");
    expect(ciMismatch({ ...rule, branch: null }, { ...job, ref: "refs/tags/v1" })).toBeNull();
    expect(ciMismatch({ ...rule, environment: "production" }, job)).toContain("no environment");
    expect(ciMismatch({ ...rule, environment: "production" }, { ...job, environment: "production" })).toBeNull();
  });
  it("reads patterns whole, with dots as dots", () => {
    expect(ciMismatch({ ...rule, branch: "release/*" }, { ...job, ref: "refs/heads/release/1.2" })).toBeNull();
    expect(ciMismatch({ ...rule, branch: "v1.0" }, { ...job, ref: "refs/heads/v1x0" })).not.toBeNull();
    expect(ciMismatch({ ...rule, branch: "refs/tags/v*" }, { ...job, ref: "refs/tags/v2" })).toBeNull();
    expect(ciMismatch(rule, { ...job, ref: "refs/heads/main2" })).not.toBeNull();
  });
  it("refuses a repository made again under the same name", () => {
    expect(ciMismatch({ ...rule, repositoryId: "42" }, job)).toBeNull();
    expect(ciMismatch({ ...rule, repositoryId: "41" }, job)).toContain("made again");
    expect(ciMismatch(rule, { ...job, repository_id: undefined })).toContain("id");
  });
  it("does not take a GitLab merge request for its source branch", () => {
    const gitlab: CiRule = { ...rule, provider: "gitlab" };
    const claims = { project_path: "acme/web", project_id: "7", ref: "main", ref_type: "branch", pipeline_source: "push" };
    expect(ciMismatch(gitlab, claims)).toBeNull();
    expect(ciMismatch(gitlab, { ...claims, pipeline_source: "merge_request_event" })).toContain("merge-requests");
    expect(ciMismatch(gitlab, { ...claims, ref_type: "tag" })).toContain("refs/tags/main");
  });
});

describe("setup", () => {
  it("reads a repository from any of its addresses", () => {
    for (const r of ["acme/web", " https://github.com/acme/web.git ", "git@github.com:acme/web.git", "https://github.com/acme/web/", "ssh://git@github.com/acme/web"])
      expect(ciRepository(r)).toBe("acme/web");
  });
  it("knows each issuer", () => {
    expect(ciIssuer("github", null)).toBe(ISS);
    expect(ciIssuer("github", "ghe.example.com")).toBe("https://ghe.example.com/_services/token");
    expect(ciIssuer("gitlab", null)).toBe("https://gitlab.com");
    expect(ciIssuer("gitlab", "git.example.com")).toBe("https://git.example.com");
  });
  it("writes a workflow that asks for this Serve's audience", () => {
    expect(ciWorkflow({ id: "t1", provider: "github", branch: "main", environment: "prod" }, AUD)).toContain(`&audience=${AUD}"`);
    expect(ciWorkflow({ id: "t1", provider: "github", branch: "main", environment: "prod" }, AUD)).toContain('    environment: "prod"\n    permissions:');
    expect(ciWorkflow({ id: "t1", provider: "gitlab", branch: null, environment: null }, AUD)).toContain(`aud: ${AUD}\n`);
    const on = (branch: string | null) => ciWorkflow({ id: "t1", provider: "github", branch, environment: null }, AUD).split("jobs:")[0];
    expect(on("main")).toBe('on:\n  push:\n    branches: ["main"]\n');
    expect(on("refs/tags/v*")).toBe('on:\n  push:\n    tags: ["v*"]\n');
    expect(on(null)).toBe("on: push\n");
  });
});
