import type * as React from "react";
import { TemplatesView } from "@/screens/templates/templates-view";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof TemplatesView>>("/api/app/templates", "Templates");
  if (!page.data) return page.state;
  return (
    <>
      <PageHeader title="Templates" />
      <PageBody>
        <TemplatesView {...page.data} />
      </PageBody>
    </>
  );
}
