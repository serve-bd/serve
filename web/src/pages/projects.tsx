import type { ProjectSummary } from "@/app/(app)/_components/project-card";
import { ProjectsScreen } from "@/app/(app)/projects/projects-list";
import { usePage } from "../use-page";

export default function Projects() {
  const page = usePage<{ projects: ProjectSummary[]; canCreate: boolean }>("/api/app/projects", "Projects");
  if (!page.data) return page.state;
  const list = /(?:^|; )serve-projects-view=list(?:;|$)/.test(document.cookie);
  return <ProjectsScreen projects={page.data.projects} initialView={list ? "list" : "grid"} canCreate={page.data.canCreate} />;
}
