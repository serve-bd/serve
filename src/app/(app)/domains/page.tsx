import { asc, eq } from "drizzle-orm";
import { requireOrg } from "@/server/auth";
import { db, schema } from "@/server/db";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { getSetting } from "@/server/settings";
import { DomainList } from "./domain-list";
import { VerifiedDomainsCard } from "./verified-domains";

export const metadata = { title: "Domains" };

export default async function DomainsPage() {
  const ctx = await requireOrg();
  const verification = !ctx.isRoot && (await getSetting("domainVerification"));
  const verified = verification
    ? await db
        .select({ id: schema.verifiedDomain.id, name: schema.verifiedDomain.name, method: schema.verifiedDomain.method, createdAt: schema.verifiedDomain.createdAt })
        .from(schema.verifiedDomain)
        .where(eq(schema.verifiedDomain.organizationId, ctx.org.id))
        .orderBy(asc(schema.verifiedDomain.name))
    : [];
  return (
    <>
      <PageHeader title="Domains" />
      <PageBody className="flex flex-col gap-6">
        <DomainList ctx={ctx} />
        {verification && <VerifiedDomainsCard rows={verified.map((v) => ({ ...v, createdAt: v.createdAt.toISOString() }))} />}
      </PageBody>
    </>
  );
}
