import type * as React from "react";
import { MembersView } from "@/screens/organization/members/members-view";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { usePage } from "@/lib/page/use-page";

export default function Members() {
  const page = usePage<React.ComponentProps<typeof MembersView>>("/api/app/members", "Members");
  if (!page.data) return page.state;
  return (
    <>
      <PageHeader title="Members" />
      <PageBody>
        <MembersView {...page.data} />
      </PageBody>
    </>
  );
}
