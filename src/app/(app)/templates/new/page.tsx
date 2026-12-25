import { redirect } from "next/navigation";
import { requireOrg } from "@/server/auth";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { TemplateEditor } from "../template-editor";
import { editorCategories, newTemplateInitial } from "../editor-data";

export const metadata = { title: "New template" };

export default async function NewTemplatePage(props: PageProps<"/templates/new">) {
  const ctx = await requireOrg();
  if (!ctx.can("integrations.manage")) redirect("/templates");
  const { from, service } = await props.searchParams;
  const initial = await newTemplateInitial(ctx.org.id, typeof from === "string" ? from : undefined, typeof service === "string" ? service : undefined);
  return (
    <>
      <PageHeader title="New template" breadcrumbs={[{ label: "Templates", href: "/templates" }]} />
      <PageBody>
        <TemplateEditor initial={initial} categories={editorCategories} />
      </PageBody>
    </>
  );
}
