import { DomainList } from "../../../domains/domain-list";
import { ProjectPageShell, projectOf } from "../project-page";

export const metadata = { title: "Domains" };

export default async function Page(props: PageProps<"/projects/[projectId]/domains">) {
  const { ctx, project } = await projectOf(props.params);
  return (
    <ProjectPageShell project={project} title="Domains">
      <DomainList ctx={ctx} projectId={project.id} />
    </ProjectPageShell>
  );
}
