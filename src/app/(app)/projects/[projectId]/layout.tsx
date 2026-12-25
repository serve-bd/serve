import { ProjectSidebar } from "./project-sidebar";

/** Gives the sidebar the project's own menu. */
export default async function ProjectLayout({ children, params }: LayoutProps<"/projects/[projectId]">) {
  const { projectId } = await params;
  return (
    <>
      <ProjectSidebar projectId={projectId} />
      {children}
    </>
  );
}
