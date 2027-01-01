import { useParams } from "react-router";
import { type MonitoringData, MonitoringPanels } from "@/app/(app)/monitoring/monitoring-panels";
import { ProjectFrame, type ProjectName } from "../project-frame";
import { usePage } from "../use-page";

export default function Page() {
  const { projectId = "" } = useParams();
  const page = usePage<{ project: ProjectName } & { monitoring: MonitoringData }>(`/api/app/projects/${encodeURIComponent(projectId)}/uptime`, "Uptime");
  if (!page.data) return page.state;
  return (
    <ProjectFrame project={page.data.project} title="Uptime">
      <MonitoringPanels {...page.data.monitoring} />
    </ProjectFrame>
  );
}
