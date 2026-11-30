import crypto from "node:crypto";
import { describe, expect, it, vi } from "vitest";

vi.mock("@/server/crypto", () => ({
  hmac: (v: string) => crypto.createHmac("sha256", "test-key").update(v).digest("hex"),
  randomSecret: (bytes = 24) => crypto.randomBytes(bytes).toString("base64url"),
  sha256: (v: string) => crypto.createHash("sha256").update(v).digest("hex"),
  timingSafeEqual: (a: string, b: string) => a.length === b.length && crypto.timingSafeEqual(Buffer.from(a), Buffer.from(b)),
}));
vi.mock("@/server/db", () => ({ db: {}, schema: {} }));
vi.mock("@/server/activity", () => ({ logActivity: async () => {} }));

const { signLink, takeLink, LINK_TTL_MS } = await import("@/server/mcp-links");
const { validRedirect, registerClient, redirectBack, exchangeCode, authorizationServerMetadata, protectedResourceMetadata } = await import("@/server/oauth");

describe("MCP file links", () => {
  it("run one request once, for its own method only", () => {
    const { code } = signLink("tok1", "POST", "/services/s1/deploy/upload", "message=hi");
    // A HEAD or GET first does not use the link up.
    expect(takeLink(code, "GET")).toBeNull();
    expect(takeLink(code, "POST")).toEqual({ t: "tok1", m: "POST", p: "/services/s1/deploy/upload", q: "message=hi" });
    expect(takeLink(code, "POST")).toBeNull();
  });

  it("refuse a changed or expired link", () => {
    const { code } = signLink("tok1", "GET", "/services/s1/backups/b1/download", "");
    const [payload, sig] = code.split(".");
    const forged = Buffer.from(JSON.stringify({ ...JSON.parse(Buffer.from(payload, "base64url").toString()), t: "someone-else" })).toString("base64url");
    expect(takeLink(`${forged}.${sig}`, "GET")).toBeNull();
    expect(takeLink("nonsense", "GET")).toBeNull();
    const old = signLink("tok1", "GET", "/x", "", Date.now() - LINK_TTL_MS - 1);
    expect(takeLink(old.code, "GET")).toBeNull();
  });
});

describe("OAuth for the MCP server", () => {
  it("sends apps back only to safe addresses", () => {
    for (const ok of [
      "https://claude.ai/api/mcp/auth_callback",
      "http://localhost:6274/oauth/callback",
      "http://127.0.0.1:33418/",
      "cursor://anysphere.cursor-retrieval/oauth/callback",
      "vscode://serve/cb",
    ])
      expect(validRedirect(ok)).toBe(true);
    for (const bad of [
      "http://evil.example.com/cb",
      "javascript:alert(1)",
      "data:text/html,x",
      "file:///etc/passwd",
      "https://claude.ai/cb#frag",
      "https://user:pw@claude.ai/cb",
      "not a url",
      "ms-msdt:/id x",
      "search-ms:query=x",
      "intent://x#Intent;end",
      "mailto:a@b.c",
      "chrome://settings",
    ])
      expect(validRedirect(bad)).toBe(false);
  });

  it("refuses registrations without safe redirects or with a client secret", async () => {
    expect((await registerClient(null)).status).toBe(400);
    expect((await registerClient({ redirect_uris: ["http://evil.example.com/cb"] })).body.error).toBe("invalid_redirect_uri");
    expect((await registerClient({ redirect_uris: ["https://a.example/cb"], token_endpoint_auth_method: "client_secret_basic" })).status).toBe(400);
    expect((await registerClient({ redirect_uris: Array(11).fill("https://a.example/cb") })).status).toBe(400);
  });

  it("refuses token requests that cannot be right before looking anything up", async () => {
    expect((await exchangeCode({ grant_type: "refresh_token" })).body.error).toBe("unsupported_grant_type");
    expect((await exchangeCode({ grant_type: "authorization_code", code: "c", client_id: "x" })).body.error).toBe("invalid_request");
    expect((await exchangeCode({ grant_type: "authorization_code", code: "c", client_id: "x", code_verifier: "short" })).body.error).toBe("invalid_request");
  });

  it("keeps the app's own query and adds the answer", () => {
    expect(redirectBack("https://app.example/cb?x=1", { code: "abc", state: "s t", error: null })).toBe("https://app.example/cb?x=1&code=abc&state=s+t");
  });

  it("describes where apps connect", () => {
    expect(authorizationServerMetadata("https://serve.example.com")).toMatchObject({
      authorization_endpoint: "https://serve.example.com/oauth/authorize",
      token_endpoint: "https://serve.example.com/api/oauth/token",
      code_challenge_methods_supported: ["S256"],
    });
    expect(protectedResourceMetadata("https://serve.example.com")).toMatchObject({
      resource: "https://serve.example.com/api/mcp",
      authorization_servers: ["https://serve.example.com"],
    });
  });
});
