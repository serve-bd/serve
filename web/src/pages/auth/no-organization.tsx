import type * as React from "react";
import { NoOrganization } from "@/screens/no-organization/no-organization";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<{ view: React.ComponentProps<typeof NoOrganization> }>("/api/app/page/no-organization", "No organization");
  return page.data ? <NoOrganization {...page.data.view} /> : page.state;
}
