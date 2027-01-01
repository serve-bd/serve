import type * as React from "react";
import { useParams } from "react-router";
import { DeployRulesSettings } from "@/app/(app)/projects/[projectId]/settings/deploys/deploy-rules";
import { usePage } from "../use-page";

export default function Page() {
  const { projectId = "" } = useParams();
  const page = usePage<React.ComponentProps<typeof DeployRulesSettings>>(`/api/app/projects/${encodeURIComponent(projectId)}/deploy-rules`, "Deploy rules");
  // Rules saved elsewhere replace what the form shows.
  return page.data ? <DeployRulesSettings key={JSON.stringify(page.data.rules)} {...page.data} /> : page.state;
}
