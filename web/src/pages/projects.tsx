import type { ProjectSummary } from "@/screens/overview/project-card";
import { ProjectsScreen } from "@/screens/projects/projects-list";
import { usePage } from "@/lib/page/use-page";

export default function Projects() {
  const page = usePage<{ projects: ProjectSummary[]; canCreate: boolean }>("/api/app/projects", "Projects", { keep: true });
  if (!page.data) return page.state;
  const list = /(?:^|; )serve-projects-view=list(?:;|$)/.test(document.cookie);
  return <ProjectsScreen projects={page.data.projects} initialView={list ? "list" : "grid"} canCreate={page.data.canCreate} />;
}
