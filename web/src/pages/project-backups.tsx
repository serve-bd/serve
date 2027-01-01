import { useParams } from "react-router";
import type { WidgetData } from "@/lib/api-types";
import { ProjectFrame, type ProjectName } from "../project-frame";
import { usePage } from "../use-page";
import { projectNodes } from "../widget-data";

export default function Page() {
  const { projectId = "" } = useParams();
  const page = usePage<{ project: ProjectName; data: WidgetData }>(`/api/app/projects/${encodeURIComponent(projectId)}/widgets/backups`, "Backups");
  if (!page.data) return page.state;
  const { backups } = projectNodes(page.data.data, ["backups"], "Last backup of each database");
  return (
    <ProjectFrame project={page.data.project} title="Backups">
      {backups}
    </ProjectFrame>
  );
}
