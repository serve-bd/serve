import type * as React from "react";
import { DomainRows } from "@/screens/domains/domain-rows";
import { VerifiedDomainsCard } from "@/screens/domains/verified-domains";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { usePage } from "@/lib/page/use-page";

type Data = { list: React.ComponentProps<typeof DomainRows>; verified: React.ComponentProps<typeof VerifiedDomainsCard>["rows"] | null };

export default function Domains() {
  const page = usePage<Data>("/api/app/domains", "Domains");
  if (!page.data) return page.state;
  return (
    <>
      <PageHeader title="Domains" />
      <PageBody className="flex flex-col gap-6">
        <DomainRows {...page.data.list} />
        {page.data.verified && <VerifiedDomainsCard rows={page.data.verified} />}
      </PageBody>
    </>
  );
}
