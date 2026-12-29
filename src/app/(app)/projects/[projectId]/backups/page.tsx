import { NoAccess } from "@/components/no-access";
import { ProjectPageShell, projectOf, projectWidgets } from "../project-page";

export const metadata = { title: "Backups" };

export default async function Page(props: PageProps<"/projects/[projectId]/backups">) {
  const { ctx, project } = await projectOf(props.params);
  if (!ctx.can("databases.backups")) return <NoAccess permission="databases.backups" />;
  const { backups } = await projectWidgets(ctx, project.id, ["backups"], "Last backup of each database");
  return (
    <ProjectPageShell project={project} title="Backups">
      {backups}
    </ProjectPageShell>
  );
}
