import { useParams } from "react-router";
import type * as React from "react";
import { DomainRows } from "@/app/(app)/domains/domain-rows";
import { ProjectFrame, type ProjectName } from "../project-frame";
import { usePage } from "../use-page";

export default function Page() {
  const { projectId = "" } = useParams();
  const page = usePage<{ project: ProjectName } & { list: React.ComponentProps<typeof DomainRows> }>(`/api/app/projects/${encodeURIComponent(projectId)}/domains`, "Domains");
  if (!page.data) return page.state;
  return (
    <ProjectFrame project={page.data.project} title="Domains">
      <DomainRows {...page.data.list} />
    </ProjectFrame>
  );
}
