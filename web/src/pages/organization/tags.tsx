import type * as React from "react";
import { NewTagButton, TagsView } from "@/screens/tags/tags-view";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { usePage } from "@/lib/page/use-page";

export default function Tags() {
  const page = usePage<React.ComponentProps<typeof TagsView>>("/api/app/tags", "Tags");
  if (!page.data) return page.state;
  return (
    <>
      <PageHeader title="Tags" actions={page.data.canManage ? <NewTagButton /> : undefined} />
      <PageBody>
        <TagsView {...page.data} />
      </PageBody>
    </>
  );
}
