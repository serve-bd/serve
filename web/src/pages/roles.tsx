import type * as React from "react";
import { RolesView } from "@/app/(app)/organization/roles/roles-view";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { usePage } from "../use-page";

export default function Roles() {
  const page = usePage<React.ComponentProps<typeof RolesView>>("/api/app/roles", "Roles");
  if (!page.data) return page.state;
  return (
    <>
      <PageHeader title="Roles" />
      <PageBody>
        <RolesView {...page.data} />
      </PageBody>
    </>
  );
}
