import type * as React from "react";
import { ServiceMetrics } from "@/screens/service/metrics/service-metrics";
import { PageBody } from "@/components/shell/page-header";
import { useServiceApi } from "@/frames/service";
import { useSearchParams } from "@/lib/navigation";
import { usePage } from "@/lib/page/use-page";

type Props = React.ComponentProps<typeof ServiceMetrics>;

export default function Page() {
  const tab = useSearchParams().get("tab");
  const page = usePage<Omit<Props, "initialTab">>(useServiceApi("metrics"), "Metrics");
  if (!page.data) return page.state;
  return (
    <PageBody>
      <ServiceMetrics {...page.data} initialTab={tab === "traffic" || (tab !== "resources" && !page.data.resources) ? "traffic" : "resources"} />
    </PageBody>
  );
}
