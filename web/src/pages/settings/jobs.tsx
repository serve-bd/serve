import type * as React from "react";
import { JobsView } from "@/screens/settings/jobs/jobs-view";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof JobsView>>("/api/app/settings/jobs", "Jobs", { keep: true });
  return page.data ? <JobsView {...page.data} /> : page.state;
}
