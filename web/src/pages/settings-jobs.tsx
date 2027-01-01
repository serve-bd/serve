import type * as React from "react";
import { JobsView } from "@/app/(app)/settings/jobs/jobs-view";
import { usePage } from "../use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof JobsView>>("/api/app/settings/jobs", "Jobs");
  return page.data ? <JobsView {...page.data} /> : page.state;
}
