import { ActivityList } from "../../../activity/activity-list";
import { ProjectPageShell, projectOf } from "../project-page";

export const metadata = { title: "Activity" };

export default async function Page(props: PageProps<"/projects/[projectId]/activity">) {
  const { ctx, project } = await projectOf(props.params);
  return (
    <ProjectPageShell project={project} title="Activity">
      <ActivityList ctx={ctx} projectId={project.id} />
    </ProjectPageShell>
  );
}
