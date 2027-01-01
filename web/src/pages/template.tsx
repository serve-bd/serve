import type * as React from "react";
import { useParams } from "react-router";
import { TemplateEditor } from "@/screens/templates/template-editor";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { useSearchParams } from "@/lib/navigation";
import { usePage } from "@/lib/page/use-page";

/** Makes a template (/templates/new) or changes one. */
export default function Page() {
  const { templateId } = useParams();
  const search = useSearchParams();
  const url = templateId ? encodeURIComponent(templateId) : `new?${search}`;
  const page = usePage<React.ComponentProps<typeof TemplateEditor>>(`/api/app/templates/${url}`, templateId ? "Edit template" : "New template");
  if (!page.data) return page.state;
  return (
    <>
      <PageHeader
        title={templateId ? page.data.initial.name : "New template"}
        description={templateId ? "Changes apply to services created from now on." : undefined}
        breadcrumbs={[{ label: "Templates", href: "/templates" }]}
      />
      <PageBody>
        <TemplateEditor key={url} {...page.data} />
      </PageBody>
    </>
  );
}
