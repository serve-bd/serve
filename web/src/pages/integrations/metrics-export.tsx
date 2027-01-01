import type * as React from "react";
import { MetricsExport } from "@/screens/integrations/metrics/metrics-export";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof MetricsExport>>("/api/app/metrics-export", "Metrics");
  return page.data ? <MetricsExport {...page.data} /> : page.state;
}
