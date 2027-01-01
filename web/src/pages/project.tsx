import * as React from "react";
import { useParams } from "react-router";
import { ProjectView } from "@/app/(app)/projects/[projectId]/project-view";
import { useSearchParams } from "@/lib/navigation";
import { usePage } from "../use-page";

export default function Page() {
  const { projectId = "" } = useParams();
  const query = useSearchParams();
  const env = query.get("env");
  const page = usePage<Omit<React.ComponentProps<typeof ProjectView>, "view">>(
    `/api/app/projects/${encodeURIComponent(projectId)}/view${env ? `?env=${encodeURIComponent(env)}` : ""}`,
    "Project",
  );
  const name = page.data?.project.name;
  React.useEffect(() => {
    if (name) document.title = name;
  }, [name]);
  if (!page.data) return page.state;
  // No view in the link: the one chosen last time (a cookie the view toggle sets).
  const view = query.get("view") ?? /(?:^|; )serve-project-view=([^;]*)/.exec(document.cookie)?.[1];
  return <ProjectView {...page.data} initialServices={page.data.initialServices} view={view === "canvas" || view === "list" ? view : "grid"} />;
}
