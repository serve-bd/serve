import { useParams } from "react-router";
import { type MonitoringData, MonitoringPanels } from "@/screens/monitoring/monitoring-panels";
import { ProjectFrame, type ProjectName } from "@/frames/project";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const { projectId = "" } = useParams();
  const page = usePage<{ project: ProjectName } & { monitoring: MonitoringData }>(`/api/app/projects/${encodeURIComponent(projectId)}/uptime`, "Uptime", { keep: true });
  if (!page.data) return page.state;
  return (
    <ProjectFrame project={page.data.project} title="Uptime">
      <MonitoringPanels {...page.data.monitoring} />
    </ProjectFrame>
  );
}
