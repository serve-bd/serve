import { useParams } from "react-router";
import { type ActivityRow, ActivityRows } from "@/screens/activity/activity-rows";
import { ProjectFrame, type ProjectName } from "@/frames/project";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const { projectId = "" } = useParams();
  const page = usePage<{ project: ProjectName } & { items: ActivityRow[] }>(`/api/app/projects/${encodeURIComponent(projectId)}/activity`, "Activity", { keep: true });
  if (!page.data) return page.state;
  return (
    <ProjectFrame project={page.data.project} title="Activity">
      <ActivityRows items={page.data.items} />
    </ProjectFrame>
  );
}
