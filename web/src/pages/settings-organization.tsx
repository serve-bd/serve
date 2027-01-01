import type * as React from "react";
import { useParams } from "react-router";
import { OrgDetails } from "@/app/(app)/settings/organizations/[orgId]/org-details";
import { usePage } from "../use-page";

export default function Page() {
  const { orgId = "" } = useParams();
  const page = usePage<React.ComponentProps<typeof OrgDetails>>(`/api/app/settings/organizations/${encodeURIComponent(orgId)}`, "Organization");
  // Another organization is another form: nothing typed for the last one stays.
  return page.data ? <OrgDetails key={orgId} {...page.data} /> : page.state;
}
