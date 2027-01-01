import { NewProjectForm } from "@/screens/projects/new/form";
import { NoAccess } from "@/components/no-access";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { useShell } from "@/frames/shell-data";
import { useTitle } from "@/lib/page/title";

export default function Page() {
  useTitle("New project");
  const { access } = useShell();
  const can = access.permissions.includes("projects.manage");
  return (
    <>
      <PageHeader title="New project" breadcrumbs={[{ label: "Projects", href: "/projects" }]} />
      {can ? (
        <PageBody className="max-w-2xl">
          <NewProjectForm />
        </PageBody>
      ) : (
        <NoAccess permission="projects.manage" />
      )}
    </>
  );
}
