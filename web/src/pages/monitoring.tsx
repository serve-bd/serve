import { type MonitoringData, MonitoringPanels } from "@/screens/monitoring/monitoring-panels";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { usePage } from "@/lib/page/use-page";

export default function Monitoring() {
  const page = usePage<MonitoringData>("/api/app/monitoring", "Monitoring", { keep: true });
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
