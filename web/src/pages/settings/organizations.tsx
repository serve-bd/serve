import type * as React from "react";
import { OrgLimitsView } from "@/screens/settings/organizations/org-limits";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof OrgLimitsView>>("/api/app/settings/organizations", "Organizations");
  return page.data ? <OrgLimitsView {...page.data} /> : page.state;
}
