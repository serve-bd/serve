import { ProjectPageShell, projectOf, projectWidgets } from "../project-page";

export const metadata = { title: "Scheduled tasks" };

export default async function Page(props: PageProps<"/projects/[projectId]/tasks">) {
  const { ctx, project } = await projectOf(props.params);
  const { tasks } = await projectWidgets(ctx, project.id, ["tasks"], "Next to run");
  return (
    <ProjectPageShell project={project} title="Scheduled tasks">
      {tasks}
    </ProjectPageShell>
  );
}
