import { Outlet, useParams } from "react-router";
import { ProjectSidebar } from "@/app/(app)/projects/[projectId]/project-sidebar";
import { useShell } from "../shell-data";

/** Gives the sidebar the project's own menu. */
export default function ProjectLayout() {
  const { projectId = "" } = useParams();
  const shell = useShell();
  return (
    <>
      <ProjectSidebar projectId={projectId} />
      {/* Another project is another page: nothing of the last one stays. */}
      <Outlet key={projectId} context={shell} />
    </>
  );
}
