import { requireOrg } from "@/server/auth";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { MonitoringView } from "./monitoring-view";

export const metadata = { title: "Monitoring" };

export default async function MonitoringPage() {
  const ctx = await requireOrg();
  return (
    <>
      <PageHeader title="Monitoring" />
      <PageBody>
        <MonitoringView ctx={ctx} />
      </PageBody>
    </>
  );
}
