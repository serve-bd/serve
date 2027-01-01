import type * as React from "react";
import { useParams } from "react-router";
import { ProjectSettings, type ProjectSettingsSection } from "@/screens/project/settings/project-settings";
import { useSearchParams } from "@/lib/navigation";
import { environmentQuery } from "@/lib/page/queries";
import { usePage } from "@/lib/page/use-page";

/** One section of a project's settings, for the environment in the address. */
export function ProjectSettingsPage({ section, title }: { section: ProjectSettingsSection; title: string }) {
  const { projectId = "" } = useParams();
  const query = useSearchParams();
  const page = usePage<Omit<React.ComponentProps<typeof ProjectSettings>, "section">>(
    `/api/app/projects/${encodeURIComponent(projectId)}/settings${environmentQuery(query)}`,
    title,
  );
  return page.data ? <ProjectSettings key={page.data.environment.id} section={section} {...page.data} /> : page.state;
}
