import { type MonitoringData, MonitoringPanels } from "@/app/(app)/monitoring/monitoring-panels";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { usePage } from "../use-page";

export default function Monitoring() {
  const page = usePage<MonitoringData>("/api/app/monitoring", "Monitoring");
  if (!page.data) return page.state;
  return (
    <>
      <PageHeader title="Monitoring" />
      <PageBody>
        <MonitoringPanels {...page.data} />
      </PageBody>
    </>
  );
}
