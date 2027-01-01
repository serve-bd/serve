import type * as React from "react";
import { MetricsExport } from "@/app/(app)/integrations/metrics/metrics-export";
import { usePage } from "../use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof MetricsExport>>("/api/app/metrics-export", "Metrics");
  return page.data ? <MetricsExport {...page.data} /> : page.state;
}
