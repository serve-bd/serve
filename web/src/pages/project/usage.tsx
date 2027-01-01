import { useParams } from "react-router";
import type { WidgetData } from "@/lib/api-types";
import { ProjectFrame, type ProjectName } from "@/frames/project";
import { usePage } from "@/lib/page/use-page";
import { projectNodes } from "@/pages/widgets";

export default function Page() {
  const { projectId = "" } = useParams();
  const page = usePage<{ project: ProjectName; data: WidgetData }>(`/api/app/projects/${encodeURIComponent(projectId)}/widgets/usage`, "Usage", { keep: true });
  if (!page.data) return page.state;
  const { traffic, busiest, storage, builds } = projectNodes(page.data.data, ["traffic", "busiest", "storage", "builds"]);
  return (
    <ProjectFrame project={page.data.project} title="Usage">
      <div className="flex flex-col gap-6">
        {traffic}
        <div className="grid grid-cols-1 items-start gap-6 @3xl/page:grid-cols-2">
          {busiest}
          {storage}
          {builds}
        </div>
      </div>
    </ProjectFrame>
  );
}
