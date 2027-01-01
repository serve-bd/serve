import type * as React from "react";
import { OrgSettings } from "@/app/(app)/organization/org-settings";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { usePage } from "../use-page";

export default function Organization() {
  const page = usePage<React.ComponentProps<typeof OrgSettings>>("/api/app/organization", "Organization settings");
  if (!page.data) return page.state;
  return (
    <>
      <PageHeader title="Organization settings" />
      <PageBody className="max-w-3xl">
        <OrgSettings {...page.data} />
      </PageBody>
    </>
  );
}
