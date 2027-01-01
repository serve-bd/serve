import type * as React from "react";
import { AddServer } from "@/app/(app)/servers/new/add-server";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { usePage } from "../use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof AddServer>>("/api/app/servers/new", "Add server");
  if (!page.data) return page.state;
  return (
    <>
      <PageHeader title="Add server" breadcrumbs={[{ label: "Servers", href: "/servers" }]} />
      <PageBody>
        <AddServer {...page.data} />
      </PageBody>
    </>
  );
}
