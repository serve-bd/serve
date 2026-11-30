import crypto from "node:crypto";
import { and, eq, gt, lt, notExists, sql } from "drizzle-orm";
import { db, schema } from "@/server/db";
import { newId } from "@/server/id";
import { randomSecret, sha256 } from "@/server/crypto";
import { logActivity } from "@/server/activity";

/*
 * OAuth 2.1 for the MCP server, so apps such as Claude and ChatGPT connect with a "Connect" button
 * instead of a pasted token. Apps register themselves (RFC 7591), a person approves on
 * /oauth/authorize, and the code is exchanged (with PKCE) for an ordinary API token: it is listed in
 * Keys & tokens, limited like any token, and revoking it disconnects the app.
 */

export const CODE_TTL_MS = 10 * 60_000;
/** Registered apps that never connected are removed after this. */
const UNUSED_CLIENT_MS = 24 * 60 * 60_000;
const MAX_REDIRECTS = 10;

/**
 * The address the app reached Serve at, so links and OAuth endpoints work from where it is: one of
 * the dashboard's own addresses (or this computer), never any Host a request names. Else the
 * dashboard address.
 */
export async function baseUrlFor(request: Request) {
  const host = (request.headers.get("x-forwarded-host") ?? request.headers.get("host") ?? "").split(",")[0].trim();
  if (host) {
    const { dashboardAddresses } = await import("@/server/auth");
    const { requestIsHttps } = await import("@/lib/request-https");
    const loopback = /^(localhost|127\.0\.0\.1|\[::1\])(:\d+)?$/.test(host);
    if (loopback || (await dashboardAddresses()).hosts.includes(host)) return `${requestIsHttps(request.headers) ? "https" : "http"}://${host}`;
  }
  const { publicBaseUrl } = await import("@/server/git/github-app");
  return ((await publicBaseUrl().catch(() => "")) || new URL(request.url).origin).replace(/\/$/, "");
}

export const authorizationServerMetadata = (base: string) => ({
  issuer: base,
  authorization_endpoint: `${base}/oauth/authorize`,
  token_endpoint: `${base}/api/oauth/token`,
  registration_endpoint: `${base}/api/oauth/register`,
  response_types_supported: ["code"],
  grant_types_supported: ["authorization_code"],
  code_challenge_methods_supported: ["S256"],
  token_endpoint_auth_methods_supported: ["none"],
  service_documentation: "https://serve.bd/docs/ai-tools/",
});

export const protectedResourceMetadata = (base: string) => ({
  resource: `${base}/api/mcp`,
  resource_name: "Serve",
  authorization_servers: [base],
  bearer_methods_supported: ["header"],
});

/** The WWW-Authenticate header of a 401 from /api/mcp: where an app finds how to connect. */
export const resourceChallenge = (base: string) => `Bearer realm="serve", resource_metadata="${base}/.well-known/oauth-protected-resource"`;

/** Schemes of desktop apps that connect with their own scheme instead of a loopback address. */
const APP_SCHEMES = ["cursor", "vscode", "vscode-insiders", "windsurf", "claude", "claude-desktop", "zed"];

/**
 * Where an app may be sent back to: https, http only on this computer (loopback, RFC 8252), or a
 * known desktop app's own scheme. No fragments or logins in the address.
 */
export function validRedirect(uri: string) {
  let url: URL;
  try {
    url = new URL(uri);
  } catch {
    return false;
  }
  if (url.hash || url.username || url.password) return false;
  const scheme = url.protocol.slice(0, -1).toLowerCase();
  if (scheme === "https") return true;
  if (scheme === "http") return ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname);
  return APP_SCHEMES.includes(scheme);
}

/** Registered apps that never connected, at most, within UNUSED_CLIENT_MS: anyone may register. */
const MAX_UNUSED_CLIENTS = 500;

export type RegisterResult = { status: number; body: Record<string, unknown> };

/** Dynamic client registration: a public app with its redirect URIs. */
export async function registerClient(input: unknown): Promise<RegisterResult> {
  const bad = (description: string): RegisterResult => ({ status: 400, body: { error: "invalid_client_metadata", error_description: description } });
  const data = (input && typeof input === "object" ? input : {}) as Record<string, unknown>;
  const uris = data.redirect_uris;
  if (!Array.isArray(uris) || !uris.length || uris.length > MAX_REDIRECTS) return bad(`Send 1 to ${MAX_REDIRECTS} redirect_uris.`);
  if (!uris.every((u) => typeof u === "string" && u.length <= 2000 && validRedirect(u)))
    return {
      status: 400,
      body: {
        error: "invalid_redirect_uri",
        error_description: "Each redirect URI must be https, http on localhost, or a known desktop app's scheme (cursor, vscode, windsurf, claude, zed), without a fragment.",
      },
    };
  const auth = data.token_endpoint_auth_method;
  if (auth !== undefined && auth !== "none") return bad("Only public apps (token_endpoint_auth_method none, with PKCE) can register.");
  const grants = data.grant_types;
  if (Array.isArray(grants) && !grants.includes("authorization_code")) return bad("The app must use the authorization_code grant.");
  const name = (typeof data.client_name === "string" && data.client_name.trim() ? data.client_name.trim() : "An app").slice(0, 60);
  // Apps register on every connect: ones that never connected do not pile up.
  await db
    .delete(schema.oauthClient)
    .where(
      and(
        lt(schema.oauthClient.createdAt, new Date(Date.now() - UNUSED_CLIENT_MS)),
        notExists(db.select({ one: sql`1` }).from(schema.apiToken).where(eq(schema.apiToken.oauthClientId, schema.oauthClient.id))),
      ),
    )
    .catch(() => {});
  const [{ unused }] = await db
    .select({ unused: sql<number>`count(*)::int` })
    .from(schema.oauthClient)
    .where(notExists(db.select({ one: sql`1` }).from(schema.apiToken).where(eq(schema.apiToken.oauthClientId, schema.oauthClient.id))));
  if (unused >= MAX_UNUSED_CLIENTS)
    return { status: 429, body: { error: "too_many_requests", error_description: "Too many apps registered without connecting. Try again tomorrow." } };
  const id = `mcp_${randomSecret(16)}`;
  await db.insert(schema.oauthClient).values({ id, name, redirectUris: uris as string[] });
  return {
    status: 201,
    body: {
      client_id: id,
      client_id_issued_at: Math.floor(Date.now() / 1000),
      client_name: name,
      redirect_uris: uris,
      grant_types: ["authorization_code"],
      response_types: ["code"],
      token_endpoint_auth_method: "none",
    },
  };
}

export async function getClient(clientId: string) {
  if (!clientId || clientId.length > 100) return null;
  const [client] = await db.select().from(schema.oauthClient).where(eq(schema.oauthClient.id, clientId));
  return client ?? null;
}

/** An approved request: a single-use code for the app. */
export async function createCode(input: {
  clientId: string;
  organizationId: string;
  userId: string;
  scopes: string[];
  projectIds: string[] | null;
  tokenDays: number | null;
  redirectUri: string;
  codeChallenge: string;
}) {
  const code = randomSecret(32);
  await db.delete(schema.oauthCode).where(lt(schema.oauthCode.expiresAt, new Date()));
  await db.insert(schema.oauthCode).values({ id: sha256(code), ...input, expiresAt: new Date(Date.now() + CODE_TTL_MS) });
  return code;
}

/** The URL the app is sent back to, with the code or the error. */
export function redirectBack(redirectUri: string, params: Record<string, string | null | undefined>) {
  const url = new URL(redirectUri);
  for (const [k, v] of Object.entries(params)) if (v) url.searchParams.set(k, v);
  return url.toString();
}

export type TokenResult = { status: number; body: Record<string, unknown> };

const s256 = (verifier: string) => crypto.createHash("sha256").update(verifier).digest("base64url");

/** The token endpoint: a code and its PKCE verifier become an API token. */
export async function exchangeCode(form: Record<string, string>): Promise<TokenResult> {
  const fail = (error: string, description: string, status = 400): TokenResult => ({ status, body: { error, error_description: description } });
  if (form.grant_type !== "authorization_code") return fail("unsupported_grant_type", "Only authorization_code is supported.");
  if (!form.code || !form.code_verifier || !form.client_id) return fail("invalid_request", "Send code, code_verifier, client_id and redirect_uri.");
  if (!/^[A-Za-z0-9._~-]{43,128}$/.test(form.code_verifier)) return fail("invalid_request", "The code_verifier must be 43 to 128 characters.");
  // Taken in one step: a code works once, even when two requests race.
  const [row] = await db
    .delete(schema.oauthCode)
    .where(and(eq(schema.oauthCode.id, sha256(form.code)), gt(schema.oauthCode.expiresAt, new Date())))
    .returning();
  if (!row) return fail("invalid_grant", "The code is unknown, used or expired.");
  if (row.clientId !== form.client_id) return fail("invalid_grant", "The code was given to another app.");
  if ((form.redirect_uri ?? "") !== row.redirectUri) return fail("invalid_grant", "The redirect_uri differs from the one approved.");
  if (s256(form.code_verifier) !== row.codeChallenge) return fail("invalid_grant", "The code_verifier does not match.");
  const client = await getClient(row.clientId);
  if (!client) return fail("invalid_client", "The app is no longer registered.");
  const { memberAccess } = await import("@/server/permissions");
  if (!(await memberAccess(row.organizationId, row.userId))) return fail("invalid_grant", "The person who approved is no longer a member.");

  const token = `srv_${randomSecret(30)}`;
  const expiresAt = row.tokenDays ? new Date(Date.now() + row.tokenDays * 86_400_000) : null;
  await db.insert(schema.apiToken).values({
    id: newId(),
    organizationId: row.organizationId,
    userId: row.userId,
    name: client.name,
    tokenHash: sha256(token),
    prefix: token.slice(0, 10),
    scopes: row.scopes,
    projectIds: row.projectIds,
    expiresAt,
    oauthClientId: client.id,
  });
  await logActivity({
    userId: row.userId,
    organizationId: row.organizationId,
    action: "token.created",
    message: `Connected ${client.name} (API token "${client.name}", ${row.scopes.join(", ")})`,
  });
  return {
    status: 200,
    body: {
      access_token: token,
      token_type: "Bearer",
      ...(expiresAt ? { expires_in: Math.floor((expiresAt.getTime() - Date.now()) / 1000) } : {}),
      scope: row.scopes.join(" "),
    },
  };
}
