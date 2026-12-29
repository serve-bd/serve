import { MonitoringView } from "../../../monitoring/monitoring-view";
import { ProjectPageShell, projectOf } from "../project-page";

export const metadata = { title: "Uptime" };

export default async function Page(props: PageProps<"/projects/[projectId]/uptime">) {
  const { ctx, project } = await projectOf(props.params);
  return (
    <ProjectPageShell project={project} title="Uptime">
      <MonitoringView ctx={ctx} projectId={project.id} />
    </ProjectPageShell>
  );
}
