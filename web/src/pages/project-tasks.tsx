import { useParams } from "react-router";
import type { WidgetData } from "@/lib/api-types";
import { ProjectFrame, type ProjectName } from "../project-frame";
import { usePage } from "../use-page";
import { projectNodes } from "../widget-data";

export default function Page() {
  const { projectId = "" } = useParams();
  const page = usePage<{ project: ProjectName; data: WidgetData }>(`/api/app/projects/${encodeURIComponent(projectId)}/widgets/tasks`, "Scheduled tasks");
  if (!page.data) return page.state;
  const { tasks } = projectNodes(page.data.data, ["tasks"], "Next to run");
  return (
    <ProjectFrame project={page.data.project} title="Scheduled tasks">
      {tasks}
    </ProjectFrame>
  );
}
