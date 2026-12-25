"use server";

import { and, eq, inArray } from "drizzle-orm";
import { headers } from "next/headers";
import { z } from "zod";
import { requestIsHttps } from "@/lib/request-https";
import { act, UserError } from "@/server/action";
import { type OrgContext, requirePermission } from "@/server/auth";
import { db, schema } from "@/server/db";
import { decrypt, encrypt } from "@/server/crypto";
import { newId } from "@/server/id";
import { hostIsPrivate } from "@/server/net/public-host";
import { oauthConfig, startOauth } from "@/server/cloudflare/oauth";
import { dropUnusedCredentials, linkAccounts, reachableAccounts } from "@/server/cloudflare/credentials";
import { Cloudflare, type CfDnsRecord, type CfSslMode } from "@/server/cloudflare/api";
import { generateSshKey, listRepositories, tokenScopeWarning, verifyGitToken, type RemoteRepo } from "@/server/git/providers";
import { listRemoteBranches, normalizeRepoUrl } from "@/server/deploy/git";
import { logActivity } from "@/server/activity";
import { leaksStoredSecret, STORAGE_KINDS } from "@/lib/storage-kinds";
import { s3Test } from "@/server/backups/s3";
import type { GitProviderType } from "@/server/db/schema";
import { getSettings, updateSettings } from "@/server/settings";
import { enqueue } from "@/server/queue";
import { syncServiceProxy } from "@/server/proxy/nginx";

/* -------------------------------------------------------------------------- */
/*                                 Cloudflare                                 */
/* -------------------------------------------------------------------------- */

async function cfAccount(orgId: string, accountId: string) {
  const [row] = await db
    .select()
    .from(schema.cloudflareAccount)
    .where(and(eq(schema.cloudflareAccount.id, accountId), eq(schema.cloudflareAccount.organizationId, orgId), eq(schema.cloudflareAccount.provider, "cloudflare")));
  if (!row) throw new UserError("Cloudflare account not found.");
  return Cloudflare.forRow(row);
}

export async function connectCloudflare(input: { name: string; apiToken: string; originCaKey?: string }) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const token = z.string().trim().min(20, "Paste a Cloudflare API token").parse(input.apiToken);
    const cf = new Cloudflare(token);
    try {
      await cf.verifyToken();
    } catch (e) {
      throw new UserError(`Cloudflare rejected the token: ${(e as Error).message}`);
    }
    const accounts = await reachableAccounts(cf).catch(() => []);
    if (!accounts.some((a) => a.zones > 0)) throw new UserError("The token works but can't see any zones. Give it Zone:Read and DNS:Edit permissions.");
    const credentialId = newId();
    await db.insert(schema.cloudflareCredential).values({
      id: credentialId,
      organizationId: ctx.org.id,
      authType: "token",
      secret: encrypt(token),
      originCaKey: input.originCaKey?.trim() ? encrypt(input.originCaKey.trim()) : null,
    });
    // One card per Cloudflare account the token reaches.
    const linked = await linkAccounts({ organizationId: ctx.org.id, credentialId, authType: "token", accounts, name: input.name });
    await logActivity({
      userId: ctx.user.id,
      organizationId: ctx.org.id,
      action: "cloudflare.connected",
      message: `Connected Cloudflare ${linked.map((a) => a.name).join(", ")} with an API token`,
    });
    return { accounts: linked.length };
  });
}

/**
 * Start "Connect with Cloudflare". Returns the address to open. With `accountId`, the sign-in renews
 * that account's access (after it was revoked or expired) and keeps its tunnels.
 */
export async function startCloudflareOauth(accountId?: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    if (!oauthConfig()) throw new UserError("Connect with Cloudflare is not set up on this instance. Paste an API token instead.");
    if (accountId) {
      const [row] = await db
        .select({ authType: schema.cloudflareCredential.authType })
        .from(schema.cloudflareAccount)
        .innerJoin(schema.cloudflareCredential, eq(schema.cloudflareAccount.credentialId, schema.cloudflareCredential.id))
        .where(and(eq(schema.cloudflareAccount.id, accountId), eq(schema.cloudflareAccount.organizationId, ctx.org.id), eq(schema.cloudflareAccount.provider, "cloudflare")));
      if (!row) throw new UserError("Cloudflare account not found.");
      // A pasted token may feed Traefik, which cannot use a token that expires.
      if (row.authType !== "oauth") throw new UserError("This account uses an API token. Disconnect it and connect again to sign in with Cloudflare.");
    }
    // The browser carries the answer back, so a private dashboard address works too. It returns to
    // the address it started from: there it is signed in, which a set dashboard domain may not be.
    const h = await headers();
    const host = (h.get("x-forwarded-host") ?? h.get("host"))?.split(",")[0]?.trim();
    const { publicBaseUrl } = await import("@/server/git/github-app");
    const base = host && /^[a-z0-9.-]+(:\d+)?$|^\[[0-9a-f:.]+\](:\d+)?$/i.test(host) ? `${requestIsHttps(h) ? "https" : "http"}://${host}` : await publicBaseUrl();
    const callback = `${base}/api/cloudflare/oauth/callback`;
    return startOauth({ userId: ctx.user.id, organizationId: ctx.org.id, accountId: accountId ?? null, callback });
  });
}

/** What stops working when an account is disconnected: its tunnels and the domains they carry. */
export async function cloudflareDisconnectImpact(accountId: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const { tunnelDomains } = await import("@/server/cloudflare/tunnels");
    const tunnels = await db
      .select({ id: schema.cloudflareTunnel.id, name: schema.cloudflareTunnel.name, serverName: schema.server.name })
      .from(schema.cloudflareTunnel)
      .innerJoin(schema.server, eq(schema.cloudflareTunnel.serverId, schema.server.id))
      .where(and(eq(schema.cloudflareTunnel.cloudflareAccountId, accountId), eq(schema.cloudflareTunnel.organizationId, ctx.org.id)));
    return Promise.all(tunnels.map(async (t) => ({ ...t, domains: (await tunnelDomains(t.id)).map((d) => d.hostname) })));
  });
}

/**
 * Disconnect an account. Its tunnels are stopped and deleted first (containers, Cloudflare
 * tunnel, the DNS records Serve made for them), so no connector keeps serving traffic.
 */
export async function disconnectCloudflare(accountId: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const [account] = await db
      .select()
      .from(schema.cloudflareAccount)
      .where(and(eq(schema.cloudflareAccount.id, accountId), eq(schema.cloudflareAccount.organizationId, ctx.org.id), eq(schema.cloudflareAccount.provider, "cloudflare")));
    if (!account) throw new UserError("Cloudflare account not found.");
    const { deleteTunnel } = await import("@/server/cloudflare/tunnels");
    const tunnels = await db.select().from(schema.cloudflareTunnel).where(eq(schema.cloudflareTunnel.cloudflareAccountId, accountId));
    const tunnelIds = tunnels.map((t) => t.id);
    const routed = tunnelIds.length ? await db.select().from(schema.domain).where(inArray(schema.domain.tunnelId, tunnelIds)) : [];
    // DNS records Serve created that point at these tunnels would only show Cloudflare errors.
    // An account whose access was revoked in Cloudflare can still be disconnected here.
    const cf = await Cloudflare.forRow(account).catch(() => null);
    for (const d of routed) {
      if (cf && d.cloudflareZoneId && d.cloudflareRecordId) await cf.deleteDnsRecord(d.cloudflareZoneId, d.cloudflareRecordId).catch(() => {});
    }
    for (const t of tunnels) await deleteTunnel(t.id);
    if (routed.length) {
      await db
        .update(schema.domain)
        .set({ cloudflareRecordId: null })
        .where(
          inArray(
            schema.domain.id,
            routed.map((d) => d.id),
          ),
        );
    }
    const settings = await getSettings();
    if (settings.dashboardTunnelId && tunnelIds.includes(settings.dashboardTunnelId)) {
      // Remember the choice so the dashboard reconnects when a tunnel runs again.
      await updateSettings({ dashboardTunnelId: null, dashboardWantsTunnel: true });
      await enqueue("proxy.sync", {});
    }
    await db.delete(schema.cloudflareAccount).where(eq(schema.cloudflareAccount.id, accountId));
    // The login goes (and its Cloudflare access ends) once no other account uses it.
    await dropUnusedCredentials(ctx.org.id);
    for (const serviceId of new Set(routed.map((d) => d.serviceId))) await syncServiceProxy(serviceId).catch(() => {});
    await logActivity({
      userId: ctx.user.id,
      organizationId: ctx.org.id,
      action: "cloudflare.disconnect",
      message: tunnels.length
        ? `Disconnected Cloudflare ${account.name} and removed ${tunnels.length} tunnel${tunnels.length === 1 ? "" : "s"}`
        : `Disconnected Cloudflare ${account.name}`,
    });
    return null;
  });
}

const recordSchema = z.object({
  type: z.enum(["A", "AAAA", "CNAME", "TXT", "MX", "NS", "CAA", "SRV"]),
  name: z.string().trim().min(1),
  content: z.string().trim().min(1),
  proxied: z.boolean().optional(),
  ttl: z.number().int().min(1).optional(),
  priority: z.number().int().min(0).optional(),
  comment: z.string().optional(),
});

export async function upsertDnsRecord(accountId: string, zoneId: string, recordId: string | null, input: z.infer<typeof recordSchema>) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const data = recordSchema.parse(input);
    const cf = await cfAccount(ctx.org.id, accountId);
    const payload: Partial<CfDnsRecord> = {
      type: data.type,
      name: data.name,
      content: data.content,
      ttl: data.ttl ?? 1,
      comment: data.comment,
      ...(["A", "AAAA", "CNAME"].includes(data.type) ? { proxied: !!data.proxied } : {}),
      ...(data.type === "MX" ? { priority: data.priority ?? 10 } : {}),
    };
    const record = recordId ? await cf.updateDnsRecord(zoneId, recordId, payload) : await cf.createDnsRecord(zoneId, payload);
    return record;
  });
}

export async function deleteDnsRecord(accountId: string, zoneId: string, recordId: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const cf = await cfAccount(ctx.org.id, accountId);
    await cf.deleteDnsRecord(zoneId, recordId);
    return null;
  });
}

export async function setZoneSsl(accountId: string, zoneId: string, mode: CfSslMode) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const cf = await cfAccount(ctx.org.id, accountId);
    await cf.setSslMode(zoneId, z.enum(["off", "flexible", "full", "strict"]).parse(mode));
    return null;
  });
}

export async function setZoneAlwaysHttps(accountId: string, zoneId: string, on: boolean) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const cf = await cfAccount(ctx.org.id, accountId);
    await cf.setAlwaysUseHttps(zoneId, on);
    return null;
  });
}

export async function purgeZoneCache(accountId: string, zoneId: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const cf = await cfAccount(ctx.org.id, accountId);
    await cf.purgeCache(zoneId);
    return null;
  });
}

/* -------------------------------------------------------------------------- */
/*                                    Git                                     */
/* -------------------------------------------------------------------------- */

export async function addGitToken(input: { provider: GitProviderType; name: string; token: string; baseUrl?: string }) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const token = z.string().trim().min(8, "Paste an access token").parse(input.token);
    const baseUrl = input.baseUrl?.trim() || null;
    await assertGitBase(ctx, baseUrl);
    if (input.provider === "bitbucket-dc" && !baseUrl) throw new UserError("Enter the address of your Bitbucket server.");
    let login: string;
    try {
      login = await verifyGitToken(input.provider, token, baseUrl, { organizationId: ctx.org.id });
    } catch (e) {
      throw new UserError((e as Error).message);
    }
    const id = newId();
    await db.insert(schema.gitCredential).values({
      id,
      organizationId: ctx.org.id,
      name: input.name.trim() || `${input.provider === "bitbucket-dc" ? "bitbucket" : input.provider} · ${login}`,
      provider: input.provider,
      secret: encrypt(token),
      publicInfo: login,
      baseUrl,
    });
    return { id, login, warning: await tokenScopeWarning(input.provider, token, baseUrl, { organizationId: ctx.org.id }) };
  });
}

/* ------------------------------- OAuth apps ------------------------------- */

const oauthAppSchema = z.object({
  provider: z.enum(["gitlab", "gitea", "bitbucket"]),
  name: z.string().trim().min(1, "Enter a name").max(60),
  baseUrl: z.union([z.url("Enter a URL like https://git.example.com").trim(), z.literal("")]).optional(),
  clientId: z.string().trim().min(4, "Paste the application ID"),
  clientSecret: z.string().trim().min(4, "Paste the secret"),
  groupPath: z.string().trim().max(200).optional(),
});

export async function createGitOAuthApp(input: z.input<typeof oauthAppSchema>) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const data = oauthAppSchema.parse(input);
    if (data.provider === "gitea" && !data.baseUrl) throw new UserError("Enter the address of your Gitea or Forgejo server.");
    await assertGitBase(ctx, data.baseUrl);
    const id = newId();
    await db.insert(schema.gitOAuthApp).values({
      id,
      organizationId: ctx.org.id,
      provider: data.provider,
      name: data.name,
      baseUrl: data.provider === "bitbucket" ? null : data.baseUrl?.replace(/\/$/, "") || null,
      clientId: data.clientId,
      clientSecret: encrypt(data.clientSecret),
      groupPath: data.provider === "gitlab" ? data.groupPath?.replace(/^\/|\/$/g, "") || null : null,
    });
    await logActivity({ userId: ctx.user.id, organizationId: ctx.org.id, action: "git.oauth.created", message: `Added OAuth app ${data.name}` });
    return { id };
  });
}

/** Deletes the app and its connection (services using it can no longer pull). */
export async function deleteGitOAuthApp(id: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const [app] = await db
      .delete(schema.gitOAuthApp)
      .where(and(eq(schema.gitOAuthApp.id, id), eq(schema.gitOAuthApp.organizationId, ctx.org.id)))
      .returning();
    if (app) await logActivity({ userId: ctx.user.id, organizationId: ctx.org.id, action: "git.oauth.deleted", message: `Removed OAuth app ${app.name}` });
    return null;
  });
}

/** URL of the provider's consent page for an OAuth app. */
export async function startGitOAuth(id: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const [app] = await db
      .select()
      .from(schema.gitOAuthApp)
      .where(and(eq(schema.gitOAuthApp.id, id), eq(schema.gitOAuthApp.organizationId, ctx.org.id)));
    if (!app) throw new UserError("OAuth app not found.");
    const { oauthBaseUrl } = await import("@/server/git/public-url");
    const { authorizeUrl, redirectUri, signOAuthState } = await import("@/server/git/oauth");
    const base = await oauthBaseUrl();
    if (!base.ok) throw new UserError(base.error);
    return authorizeUrl(app, redirectUri(base.url, app.provider), signOAuthState({ appId: app.id, organizationId: ctx.org.id, userId: ctx.user.id }));
  });
}

/* ---------------------------- Service webhooks ---------------------------- */

export async function registerServiceWebhook(serviceId: string) {
  return act(async () => {
    const ctx = await requirePermission("services.manage");
    const { serviceInOrg } = await import("@/server/services/access");
    await serviceInOrg(serviceId, ctx.org.id);
    const { registerRepoWebhook } = await import("@/server/git/repo-webhooks");
    const hook = await registerRepoWebhook(serviceId);
    if (!hook) throw new UserError("This service's git credential cannot manage webhooks. Add the webhook URL on the repository yourself.");
    if (hook.error) throw new UserError(hook.error);
    return hook;
  });
}

export async function removeServiceWebhook(serviceId: string) {
  return act(async () => {
    const ctx = await requirePermission("services.manage");
    const { serviceInOrg } = await import("@/server/services/access");
    const { service } = await serviceInOrg(serviceId, ctx.org.id);
    if (service.source?.type !== "git") return null;
    const { removeRepoWebhook } = await import("@/server/git/repo-webhooks");
    const error = await removeRepoWebhook(service.source);
    if (error) throw new UserError(`Could not remove the webhook: ${error}`);
    await db
      .update(schema.service)
      .set({ source: { ...service.source, webhook: null } })
      .where(eq(schema.service.id, serviceId));
    return null;
  });
}

export async function createDeployKey(name: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const key = await generateSshKey(
      name
        .trim()
        .replace(/[^\w.@+-]+/g, "-")
        .replace(/^-+|-+$/g, "") || ctx.org.slug,
    );
    const id = newId();
    await db.insert(schema.gitCredential).values({
      id,
      organizationId: ctx.org.id,
      name: name.trim() || "Deploy key",
      provider: "ssh",
      secret: encrypt(key.privateKey),
      publicInfo: key.publicKey,
    });
    return { id, publicKey: key.publicKey };
  });
}

export async function deleteGitCredential(id: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    // Services that used it switch to another login of the organization for the same host now;
    // the ones no login fits are named, so someone can choose one before their next deploy.
    const { replacementGitLogin } = await import("@/server/deploy/git");
    const users = (
      await db
        .select({ id: schema.service.id, name: schema.service.name, source: schema.service.source })
        .from(schema.service)
        .innerJoin(schema.project, eq(schema.service.projectId, schema.project.id))
        .where(eq(schema.project.organizationId, ctx.org.id))
    ).filter((s) => s.source?.type === "git" && s.source.credentialId === id);
    const stranded: string[] = [];
    for (const s of users) {
      if (s.source?.type !== "git") continue;
      const login = await replacementGitLogin(ctx.org.id, s.source.repository, id);
      if (login)
        await db
          .update(schema.service)
          .set({ source: { ...s.source, credentialId: login.id } })
          .where(eq(schema.service.id, s.id));
      else stranded.push(s.name);
    }
    await db.delete(schema.gitCredential).where(and(eq(schema.gitCredential.id, id), eq(schema.gitCredential.organizationId, ctx.org.id)));
    return stranded.length
      ? {
          warning: `${stranded.join(", ")} used this login and no other login fits ${stranded.length === 1 ? "its repository" : "their repositories"}: choose one in Settings → Source before the next deploy.`,
        }
      : null;
  });
}

export async function fetchRepositories(credentialId: string): Promise<{ ok: true; data: RemoteRepo[] } | { ok: false; error: string }> {
  return act(async () => {
    const ctx = await requirePermission("services.manage");
    const [cred] = await db
      .select()
      .from(schema.gitCredential)
      .where(and(eq(schema.gitCredential.id, credentialId), eq(schema.gitCredential.organizationId, ctx.org.id)));
    if (!cred || cred.provider === "ssh") return [];
    if (cred.provider === "github-app") {
      const { listAppRepositories } = await import("@/server/git/github-app");
      return listAppRepositories(cred);
    }
    const { withCredentialToken } = await import("@/server/git/oauth");
    const [app] = cred.oauthAppId ? await db.select().from(schema.gitOAuthApp).where(eq(schema.gitOAuthApp.id, cred.oauthAppId)) : [];
    return withCredentialToken(cred, (token) =>
      listRepositories(cred.provider, token, cred.baseUrl, { oauth: !!cred.oauthAppId, group: app?.groupPath, organizationId: cred.organizationId }),
    );
  });
}

export async function fetchBranches(repository: string, credentialId: string | null) {
  return act(async () => {
    const ctx = await requirePermission("services.manage");
    if (credentialId) {
      const [cred] = await db
        .select({ id: schema.gitCredential.id })
        .from(schema.gitCredential)
        .where(and(eq(schema.gitCredential.id, credentialId), eq(schema.gitCredential.organizationId, ctx.org.id)));
      if (!cred) throw new UserError("Credential not found.");
    }
    const normalized = normalizeRepoUrl(repository);
    // git ls-remote runs on the dashboard host: other organizations may only ask public servers.
    const host = normalized.includes("://") ? new URL(normalized).hostname : (/^[\w.-]+@([\w.-]+):/.exec(normalized)?.[1] ?? "");
    if (!ctx.isRoot && (!host || (await hostIsPrivate(host)))) throw new UserError("That git server is on a private network or does not resolve.");
    try {
      return await listRemoteBranches({ type: "git", repository: normalized, branch: "main", credentialId }, ctx.org.id);
    } catch {
      throw new UserError("Could not reach the repository. Check the URL and access.");
    }
  });
}

/* -------------------------------------------------------------------------- */
/*                               Backup storage                               */
/* -------------------------------------------------------------------------- */

const bucketSchema = z.object({
  kind: z.literal("s3").default("s3"),
  name: z.string().trim().min(1).max(60),
  endpoint: z
    .string()
    .trim()
    .min(3)
    .refine((v) => {
      try {
        const u = new URL(v.includes("://") ? v : `https://${v}`);
        return (u.protocol === "https:" || u.protocol === "http:") && !u.username && !u.password;
      } catch {
        return false;
      }
    }, "Enter an http or https address like https://s3.eu-central-1.amazonaws.com"),
  region: z
    .string()
    .trim()
    .regex(/^[a-z0-9-]*$/i, "Use letters, digits and dashes")
    .default("auto"),
  bucket: z
    .string()
    .trim()
    .regex(/^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$/, "Use a bucket name: letters, digits, dots, dashes and underscores"),
  accessKeyId: z.string().trim().min(1),
  secretAccessKey: z.string().trim().min(1),
  pathPrefix: z
    .string()
    .trim()
    .refine((v) => !v.split("/").includes(".."), "The path prefix cannot contain ..")
    .default(""),
});

const oneLine = z
  .string()
  .trim()
  .min(1)
  .refine((v) => !/[\r\n\0]/.test(v), "Use one line");

/** A folder on an SFTP, FTPS or WebDAV server. Stored in the same columns as a bucket. */
const folderSchema = z
  .object({
    kind: z.enum(["sftp", "ftps", "webdav"]),
    name: z.string().trim().min(1).max(60),
    endpoint: z.string().trim().min(3).max(500),
    bucket: oneLine.refine((v) => !v.split("/").includes("..") && !/^\/*$/.test(v), "Enter a folder, like serve-backups"),
    accessKeyId: oneLine,
    secretAccessKey: z.string().trim().min(1),
    /** SFTP: accept the host key it shows now. FTPS and WebDAV: accept its own certificate. */
    trust: z.boolean().default(false),
  })
  .transform((v, issues) => {
    const fail = (message: string) => {
      issues.addIssue({ code: "custom", message });
      return z.NEVER;
    };
    if (v.kind !== "sftp" && /[\r\n]/.test(v.secretAccessKey)) return fail("The password must be one line.");
    let url: URL;
    try {
      url = new URL(v.endpoint.includes("://") ? v.endpoint : `${v.kind === "webdav" ? "https" : v.kind}://${v.endpoint}`);
    } catch {
      return fail("Enter the server's address.");
    }
    if (url.username || url.password) return fail("Leave the user name and password out of the address.");
    if (v.kind === "webdav") {
      if (url.protocol !== "https:" && url.protocol !== "http:") return fail("Enter an http or https address.");
      return { ...v, endpoint: `${url.origin}${url.pathname.replace(/\/+$/, "")}`, region: "", pathPrefix: "" };
    }
    if (url.protocol !== `${v.kind}:` || !url.hostname) return fail(`Enter the server's address, like ${STORAGE_KINDS[v.kind].placeholder}`);
    if (url.pathname.replace(/\//g, "")) return fail("Put the folder in its own field.");
    return { ...v, endpoint: `${v.kind}://${url.hostname}:${url.port || STORAGE_KINDS[v.kind].port}`, region: "", pathPrefix: "" };
  });

const s3Schema = z.union([folderSchema, bucketSchema]);
type S3Input = z.input<typeof bucketSchema> | z.input<typeof folderSchema>;

/** A union reports every branch's problems; only the chosen kind's are of use. */
const parseStorage = (input: unknown) => {
  const kind = (input as { kind?: string } | null)?.kind;
  return kind && kind !== "s3" ? folderSchema.parse(input) : bucketSchema.parse(input);
};

/** Checks the storage before it is saved and answers its columns, with the server's pinned key. */
async function checkStorage(ctx: OrgContext, data: z.output<typeof s3Schema>, stored?: typeof schema.s3Destination.$inferSelect) {
  await assertS3Endpoint(ctx, data.endpoint);
  // The connection itself refuses private addresses too (DNS can change after the check).
  const cfg = { ...data, publicOnly: !ctx.isRoot };
  let hostKey: string | null = null;
  try {
    if (data.kind === "s3") await s3Test(cfg);
    else {
      const same = stored?.kind === data.kind && stored.endpoint === data.endpoint;
      const { remoteTest } = await import("@/server/backups/remote");
      hostKey = await remoteTest({ ...cfg, hostKey: data.kind === "sftp" && same ? stored.hostKey : null }, data.trust);
    }
  } catch (e) {
    throw new UserError(`Could not use this storage: ${(e as Error).message}`);
  }
  const { trust: _, ...columns } = { trust: false, ...data };
  return { ...columns, hostKey, secretAccessKey: encrypt(data.secretAccessKey) };
}

/**
 * Storage on a private address (a MinIO next to Serve) is for the Root organization only:
 * for others the dashboard would be sending requests into the server's own network.
 */
async function assertS3Endpoint(ctx: OrgContext, endpoint: string) {
  if (!ctx.isRoot && (await hostIsPrivate(endpoint))) throw new UserError("That storage address is on a private network or does not resolve. Use a public endpoint.");
}

/** Self-hosted git servers on a private address are for the Root organization only (same reason as storage). */
async function assertGitBase(ctx: OrgContext, baseUrl: string | null | undefined) {
  if (!baseUrl) return;
  let url: URL;
  try {
    url = new URL(baseUrl);
  } catch {
    throw new UserError("Enter a URL like https://git.example.com");
  }
  if (url.protocol !== "https:" && url.protocol !== "http:") throw new UserError("Enter an http or https URL.");
  if (!ctx.isRoot && (await hostIsPrivate(baseUrl))) throw new UserError("That git server is on a private network or does not resolve.");
}

export async function addS3Destination(input: S3Input) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const values = await checkStorage(ctx, parseStorage(input));
    const id = newId();
    await db.insert(schema.s3Destination).values({ id, organizationId: ctx.org.id, ...values });
    return { id };
  });
}

type KeepsKeys<T> = T extends unknown ? Omit<T, "secretAccessKey" | "accessKeyId"> & { accessKeyId?: string; secretAccessKey?: string } : never;

/** Edit a destination. Access is checked before saving. */
export async function updateS3Destination(id: string, input: KeepsKeys<S3Input>) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const [row] = await db
      .select()
      .from(schema.s3Destination)
      .where(and(eq(schema.s3Destination.id, id), eq(schema.s3Destination.organizationId, ctx.org.id)));
    if (!row) throw new UserError("Destination not found.");
    // Empty key fields keep the stored credentials.
    const typed = input.secretAccessKey?.trim();
    const data = parseStorage({
      ...input,
      kind: input.kind ?? row.kind,
      accessKeyId: input.accessKeyId?.trim() || row.accessKeyId,
      secretAccessKey: typed || decrypt(row.secretAccessKey),
    });
    if (!typed && leaksStoredSecret(row, data)) throw new UserError("Enter the password again: the storage is at another address.");
    await db
      .update(schema.s3Destination)
      .set(await checkStorage(ctx, data, row))
      .where(eq(schema.s3Destination.id, id));
    return null;
  });
}

export async function deleteS3Destination(id: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    await db.delete(schema.s3Destination).where(and(eq(schema.s3Destination.id, id), eq(schema.s3Destination.organizationId, ctx.org.id)));
    return null;
  });
}

export async function testS3Destination(id: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const [row] = await db
      .select()
      .from(schema.s3Destination)
      .where(and(eq(schema.s3Destination.id, id), eq(schema.s3Destination.organizationId, ctx.org.id)));
    if (!row) throw new UserError("Destination not found.");
    await assertS3Endpoint(ctx, row.endpoint);
    try {
      const cfg = { ...row, secretAccessKey: decrypt(row.secretAccessKey), publicOnly: !ctx.isRoot };
      if (row.kind === "s3") await s3Test(cfg);
      else await (await import("@/server/backups/remote")).remoteTest(cfg);
    } catch (e) {
      throw new UserError(`Could not use this storage: ${(e as Error).message}`);
    }
    return null;
  });
}

/** Find the DNS zone (across connected accounts of every provider) that owns a hostname. */
export async function findCloudflareZone(hostname: string) {
  return act(async () => {
    const ctx = await requirePermission("domains.manage");
    const accounts = await db.select().from(schema.cloudflareAccount).where(eq(schema.cloudflareAccount.organizationId, ctx.org.id));
    for (const account of accounts) {
      try {
        const cf = await Cloudflare.forRow(account);
        const zone = await cf.zoneFor(hostname);
        if (zone) return { accountId: account.id, accountName: account.name, provider: account.provider, zoneId: zone.id, zoneName: zone.name };
      } catch {
        // try next account
      }
    }
    return null;
  });
}

/** Prepare the GitHub App manifest form. The browser posts it to GitHub. */
export async function startGithubApp(input: { organization?: string }) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const { buildManifest, signState } = await import("@/server/git/github-app");
    const owner = input.organization?.trim();
    if (owner && !/^[A-Za-z0-9](?:[A-Za-z0-9-]{0,38})$/.test(owner)) throw new UserError("Enter a valid GitHub organization name.");
    if (owner) {
      const res = await fetch(`https://api.github.com/orgs/${owner}`, {
        headers: { accept: "application/vnd.github+json", "user-agent": "serve" },
        signal: AbortSignal.timeout(8000),
      }).catch(() => null);
      if (res?.status === 404) throw new UserError(`GitHub has no organization named ${owner}. Check the name, or pick Personal account.`);
    }
    const credentialId = newId();
    const state = signState({ credentialId, organizationId: ctx.org.id, userId: ctx.user.id, ...(owner ? { owner } : {}) });
    const base = owner ? `https://github.com/organizations/${owner}/settings/apps/new` : "https://github.com/settings/apps/new";
    return { action: `${base}?state=${encodeURIComponent(state)}`, manifest: JSON.stringify(await buildManifest(credentialId)) };
  });
}

/** Link to manage which repositories the app can access. */
export async function githubAppInstallUrl(credentialId: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const [cred] = await db
      .select()
      .from(schema.gitCredential)
      .where(and(eq(schema.gitCredential.id, credentialId), eq(schema.gitCredential.organizationId, ctx.org.id)));
    if (cred?.provider !== "github-app") throw new UserError("GitHub App not found.");
    const { readAppSecret, signState } = await import("@/server/git/github-app");
    const secret = readAppSecret(cred);
    const state = signState({ credentialId, organizationId: ctx.org.id, userId: ctx.user.id });
    return `${secret.htmlUrl}/installations/new?state=${encodeURIComponent(state)}`;
  });
}

/* -------------------------------------------------------------------------- */
/*                             Cloudflare Tunnels                             */
/* -------------------------------------------------------------------------- */

/** Create a tunnel from a server to a connected Cloudflare account. */
export async function enableTunnel(cloudflareAccountId: string, serverId: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const [account] = await db
      .select()
      .from(schema.cloudflareAccount)
      .where(
        and(eq(schema.cloudflareAccount.id, cloudflareAccountId), eq(schema.cloudflareAccount.organizationId, ctx.org.id), eq(schema.cloudflareAccount.provider, "cloudflare")),
      );
    if (!account) throw new UserError("Cloudflare account not found.");
    const [server] = await db.select().from(schema.server).where(eq(schema.server.id, serverId));
    const { serverAllowsOrg } = await import("@/server/servers/access");
    if (!server || !serverAllowsOrg(server, ctx.org.id)) throw new UserError("Server not found.");
    if (!server.isLocal && server.status !== "ready") throw new UserError(`${server.name} is not ready. Validate it first.`);
    const { createTunnel, reattachTunnelDomains } = await import("@/server/cloudflare/tunnels");
    let tunnel: Awaited<ReturnType<typeof createTunnel>>;
    try {
      tunnel = await createTunnel({ organizationId: ctx.org.id, cloudflareAccountId, serverId });
    } catch (e) {
      throw new UserError((e as Error).message);
    }
    await logActivity({
      userId: ctx.user.id,
      organizationId: ctx.org.id,
      action: "tunnel.create",
      message: `Created a Cloudflare Tunnel from ${server.name} to ${account.name}`,
    });
    // Domains that used a tunnel on this server before (account reconnected, tunnel recreated) come back.
    const revived = await reattachTunnelDomains(tunnel).catch(() => null);
    // The page shows the row from this right away: its own refresh waits for other actions still running.
    return {
      tunnel: {
        id: tunnel.id,
        accountId: tunnel.cloudflareAccountId,
        serverId: tunnel.serverId,
        name: tunnel.name,
        cfTunnelId: tunnel.cfTunnelId,
        status: tunnel.status,
        statusMessage: tunnel.statusMessage,
        createdAt: tunnel.createdAt.toISOString(),
        updatedAt: tunnel.updatedAt.toISOString(),
        domains: [],
      },
      reconnected: revived?.reconnected ?? [],
      failed: revived?.failed ?? [],
    };
  });
}

export async function disableTunnel(tunnelId: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const [tunnel] = await db
      .select()
      .from(schema.cloudflareTunnel)
      .where(and(eq(schema.cloudflareTunnel.id, tunnelId), eq(schema.cloudflareTunnel.organizationId, ctx.org.id)));
    if (!tunnel) throw new UserError("Tunnel not found.");
    // An app's shared tunnel goes when its app turns Closest server off: that moves its domains back first.
    if (tunnel.serviceId) throw new UserError("This tunnel sends an app's visitors to its closest server. Turn Closest server off in the app's Servers settings to remove it.");
    const { deleteTunnel } = await import("@/server/cloudflare/tunnels");
    // Domains on it stop working but keep wanting a tunnel: they reconnect when one runs on the server again.
    const routed = await db.select({ serviceId: schema.domain.serviceId }).from(schema.domain).where(eq(schema.domain.tunnelId, tunnelId));
    await deleteTunnel(tunnelId);
    for (const serviceId of new Set(routed.map((d) => d.serviceId))) await syncServiceProxy(serviceId).catch(() => {});
    await logActivity({ userId: ctx.user.id, organizationId: ctx.org.id, action: "tunnel.delete", message: `Removed the Cloudflare Tunnel ${tunnel.name}` });
    return null;
  });
}

/** Domains (and the dashboard) that stop working when a tunnel is removed. */
export async function tunnelImpact(tunnelId: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const [tunnel] = await db
      .select({ id: schema.cloudflareTunnel.id })
      .from(schema.cloudflareTunnel)
      .where(and(eq(schema.cloudflareTunnel.id, tunnelId), eq(schema.cloudflareTunnel.organizationId, ctx.org.id)));
    if (!tunnel) throw new UserError("Tunnel not found.");
    const { tunnelDomains } = await import("@/server/cloudflare/tunnels");
    return (await tunnelDomains(tunnelId)).map((d) => d.hostname);
  });
}

async function orgTunnel(tunnelId: string, organizationId: string) {
  const [tunnel] = await db
    .select()
    .from(schema.cloudflareTunnel)
    .where(and(eq(schema.cloudflareTunnel.id, tunnelId), eq(schema.cloudflareTunnel.organizationId, organizationId)));
  if (!tunnel) throw new UserError("Tunnel not found.");
  return tunnel;
}

/** Live connections and connector state of one tunnel (shown when its row is opened). */
export async function tunnelDetails(tunnelId: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const tunnel = await orgTunnel(tunnelId, ctx.org.id);
    const { tunnelDetails: details, refreshTunnelStatus } = await import("@/server/cloudflare/tunnels");
    const [result] = await Promise.all([details(tunnel), refreshTunnelStatus(tunnel)]);
    return result;
  });
}

export async function restartTunnelConnector(tunnelId: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const tunnel = await orgTunnel(tunnelId, ctx.org.id);
    const { restartTunnelConnector: restart } = await import("@/server/cloudflare/tunnels");
    try {
      await restart(tunnel);
    } catch (e) {
      throw new UserError(`Could not restart the connector: ${(e as Error).message}`);
    }
    await logActivity({ userId: ctx.user.id, organizationId: ctx.org.id, action: "tunnel.restart", message: `Restarted the connector of the Cloudflare Tunnel ${tunnel.name}` });
    return null;
  });
}

/** Update the connector to the newest image without dropping traffic. */
export async function updateTunnelConnector(tunnelId: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const tunnel = await orgTunnel(tunnelId, ctx.org.id);
    const { updateTunnelConnector: update } = await import("@/server/cloudflare/tunnels");
    try {
      await update(tunnel);
    } catch (e) {
      throw new UserError(`Could not update the connector: ${(e as Error).message}`);
    }
    await logActivity({ userId: ctx.user.id, organizationId: ctx.org.id, action: "tunnel.update", message: `Updated the connector of the Cloudflare Tunnel ${tunnel.name}` });
    return null;
  });
}

/** Refresh the status of this organization's tunnels that are still starting or down. */
export async function refreshTunnels() {
  return act(async () => {
    const ctx = await requirePermission("projects.view");
    const { refreshTunnelStatus } = await import("@/server/cloudflare/tunnels");
    const tunnels = await db.select().from(schema.cloudflareTunnel).where(eq(schema.cloudflareTunnel.organizationId, ctx.org.id));
    // Tunnels in error keep the reason the worker or the setup recorded; Cloudflare would only say "down".
    const waiting = tunnels.filter((t) => t.status !== "healthy" && t.status !== "error");
    await Promise.all(waiting.map((t) => refreshTunnelStatus(t)));
    return null;
  });
}
