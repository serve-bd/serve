import { and, eq, ne, sql } from "drizzle-orm";
import type { PlainDnsProvider } from "@/lib/dns-providers";
import { requireOrg } from "@/server/auth";
import { NoAccess } from "@/components/no-access";
import { Cloudflare } from "@/server/cloudflare/api";
import { db, schema } from "@/server/db";
import { DnsAccounts, type DnsAccountItem } from "./dns-accounts";

export const metadata = { title: "DNS providers" };

export default async function DnsProvidersPage() {
  const ctx = await requireOrg();
  if (!ctx.can("integrations.manage")) return <NoAccess permission="integrations.manage" />;
  const rows = await db
    .select({
      account: schema.cloudflareAccount,
      used: sql<number>`(select count(*)::int from ${schema.domain} where ${schema.domain.cloudflareAccountId} = ${schema.cloudflareAccount.id})`,
    })
    .from(schema.cloudflareAccount)
    .where(and(eq(schema.cloudflareAccount.organizationId, ctx.org.id), ne(schema.cloudflareAccount.provider, "cloudflare")))
    .orderBy(schema.cloudflareAccount.name);
  const accounts: DnsAccountItem[] = await Promise.all(
    rows.map(async ({ account, used }) => {
      const base = { id: account.id, name: account.name, provider: account.provider as PlainDnsProvider, used, createdAt: account.createdAt.toISOString() };
      try {
        const zones = await (await Cloudflare.forRow(account)).zones();
        return { ...base, zones: zones.map((z) => ({ name: z.name, active: z.status === "active" })), error: null };
      } catch (e) {
        return { ...base, zones: [], error: (e as Error).message };
      }
    }),
  );
  return <DnsAccounts accounts={accounts} />;
}
