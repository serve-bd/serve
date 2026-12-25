"use server";

import { and, eq } from "drizzle-orm";
import { z } from "zod";
import { dnsProviders, plainDnsProviders, type PlainDnsProvider } from "@/lib/dns-providers";
import { act, UserError } from "@/server/action";
import { logActivity } from "@/server/activity";
import { requirePermission } from "@/server/auth";
import { dropUnusedCredentials } from "@/server/cloudflare/credentials";
import { plainDnsClient } from "@/server/cloudflare/plain-dns";
import { decrypt, encrypt } from "@/server/crypto";
import { db, schema } from "@/server/db";
import { newId } from "@/server/id";
import { enqueue } from "@/server/queue";

const accountSchema = z.object({
  provider: z.enum(plainDnsProviders as [PlainDnsProvider, ...PlainDnsProvider[]]),
  name: z.string().trim().max(80).optional(),
  token: z.string().trim().max(500).optional(),
});

async function ownAccount(id: string, orgId: string) {
  const [row] = await db
    .select()
    .from(schema.cloudflareAccount)
    .where(and(eq(schema.cloudflareAccount.id, id), eq(schema.cloudflareAccount.organizationId, orgId)));
  if (!row || row.provider === "cloudflare") throw new UserError("DNS account not found.");
  return row;
}

/** The token reaches at least one zone and may change its records. Returns the zones. */
async function checkToken(provider: PlainDnsProvider, token: string) {
  const { label } = dnsProviders[provider];
  const client = plainDnsClient(provider, token);
  const zones = await client.zones().catch((e: Error) => {
    throw new UserError(`${label} did not accept the token: ${e.message}`);
  });
  if (!zones.length) throw new UserError(`The token works, but there is no domain in this ${label} account yet. Add one there first.`);
  const writable = await client.canWrite(zones[0].id).catch((e: Error) => {
    throw new UserError(`${label} did not answer: ${e.message}`);
  });
  if (!writable) throw new UserError("This token can only read. Create one that can also change DNS records.");
  return zones;
}

export async function addDnsAccount(input: z.input<typeof accountSchema>) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const data = accountSchema.parse(input);
    if (!data.token) throw new UserError("Paste an API token.");
    const zones = await checkToken(data.provider, data.token);
    const saved = await db
      .select({ name: schema.cloudflareAccount.name, secret: schema.cloudflareCredential.secret })
      .from(schema.cloudflareAccount)
      .innerJoin(schema.cloudflareCredential, eq(schema.cloudflareAccount.credentialId, schema.cloudflareCredential.id))
      .where(and(eq(schema.cloudflareAccount.organizationId, ctx.org.id), eq(schema.cloudflareAccount.provider, data.provider)));
    const same = saved.find((s) => decrypt(s.secret) === data.token);
    if (same) throw new UserError(`This token is already connected as ${same.name}.`);
    const id = newId();
    const credentialId = newId();
    const name = data.name || dnsProviders[data.provider].label;
    await db.transaction(async (tx) => {
      await tx.insert(schema.cloudflareCredential).values({ id: credentialId, organizationId: ctx.org.id, authType: "token", secret: encrypt(data.token!) });
      await tx.insert(schema.cloudflareAccount).values({ id, organizationId: ctx.org.id, provider: data.provider, name, nameFromCloudflare: false, credentialId });
    });
    await logActivity({ userId: ctx.user.id, organizationId: ctx.org.id, action: "dns.connected", message: `Connected ${dnsProviders[data.provider].label} DNS ${name}` });
    return { id, zones: zones.length };
  });
}

/** Rename an account or give it a new token. Its domains and certificates stay. */
export async function updateDnsAccount(id: string, input: { name?: string; token?: string }) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const row = await ownAccount(id, ctx.org.id);
    const data = accountSchema.omit({ provider: true }).parse(input);
    if (data.token) {
      await checkToken(row.provider as PlainDnsProvider, data.token);
      await db
        .update(schema.cloudflareCredential)
        .set({ secret: encrypt(data.token) })
        .where(eq(schema.cloudflareCredential.id, row.credentialId));
      // Traefik holds the token for its own certificates.
      await enqueue("proxy.sync", {});
    }
    if (data.name) await db.update(schema.cloudflareAccount).set({ name: data.name }).where(eq(schema.cloudflareAccount.id, id));
    return null;
  });
}

export async function testDnsAccount(id: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const row = await ownAccount(id, ctx.org.id);
    const [credential] = await db.select().from(schema.cloudflareCredential).where(eq(schema.cloudflareCredential.id, row.credentialId));
    await checkToken(row.provider as PlainDnsProvider, decrypt(credential.secret));
    return null;
  });
}

/** Forget an account. The records Serve made stay, so nothing that runs goes offline. */
export async function deleteDnsAccount(id: string) {
  return act(async () => {
    const ctx = await requirePermission("integrations.manage");
    const row = await ownAccount(id, ctx.org.id);
    await db.delete(schema.cloudflareAccount).where(eq(schema.cloudflareAccount.id, id));
    await dropUnusedCredentials(ctx.org.id);
    await logActivity({ userId: ctx.user.id, organizationId: ctx.org.id, action: "dns.disconnected", message: `Disconnected ${dnsProviders[row.provider].label} DNS ${row.name}` });
    return null;
  });
}
