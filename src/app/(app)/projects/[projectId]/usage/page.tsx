import { ProjectPageShell, projectOf, projectWidgets } from "../project-page";

export const metadata = { title: "Usage" };

export default async function Page(props: PageProps<"/projects/[projectId]/usage">) {
  const { ctx, project } = await projectOf(props.params);
  const { traffic, busiest, storage, builds } = await projectWidgets(ctx, project.id, ["traffic", "busiest", "storage", "builds"]);
  return (
    <ProjectPageShell project={project} title="Usage">
      <div className="flex flex-col gap-6">
        {traffic}
        <div className="grid grid-cols-1 items-start gap-6 @3xl/page:grid-cols-2">
          {busiest}
          {storage}
          {builds}
        </div>
      </div>
    </ProjectPageShell>
  );
}
