import type * as React from "react";
import { useParams } from "react-router";
import { ZoneManager } from "@/app/(app)/integrations/cloudflare/[accountId]/[zoneId]/zone-manager";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { usePage } from "../use-page";

type Data = { header: React.ComponentProps<typeof PageHeader>; zone: React.ComponentProps<typeof ZoneManager> };

export default function Page() {
  const { accountId = "", zoneId = "" } = useParams();
  const page = usePage<Data>(`/api/app/page/cloudflare-zone/${encodeURIComponent(accountId)}/${encodeURIComponent(zoneId)}`, "Cloudflare");
  if (!page.data) return page.state;
  return (
    <>
      <PageHeader {...page.data.header} />
      <PageBody>
        <ZoneManager {...page.data.zone} />
      </PageBody>
    </>
  );
}
