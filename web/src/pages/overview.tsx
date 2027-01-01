import * as React from "react";
import { CustomizeButton, Dashboard, DashboardProvider } from "@/screens/overview/dashboard";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { usePage } from "@/lib/page/use-page";
import { type OverviewData, overviewProps } from "@/pages/widgets";

export default function Overview() {
  const page = usePage<OverviewData>("/api/app/overview", "Overview");
  const props = React.useMemo(() => page.data && overviewProps(page.data), [page.data]);
  if (!props) return page.state;
  return (
    <DashboardProvider>
      <PageHeader title="Overview" actions={<CustomizeButton />} />
      <PageBody>
        <Dashboard {...props} />
      </PageBody>
    </DashboardProvider>
  );
}
