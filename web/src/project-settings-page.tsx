import type * as React from "react";
import { useParams } from "react-router";
import { ProjectSettings, type ProjectSettingsSection } from "@/app/(app)/projects/[projectId]/settings/project-settings";
import { useSearchParams } from "@/lib/navigation";
import { usePage } from "./use-page";

/** One section of a project's settings, for the environment in the address. */
export function ProjectSettingsPage({ section, title }: { section: ProjectSettingsSection; title: string }) {
  const { projectId = "" } = useParams();
  const env = useSearchParams().get("env");
  const page = usePage<Omit<React.ComponentProps<typeof ProjectSettings>, "section">>(
    `/api/app/projects/${encodeURIComponent(projectId)}/settings${env ? `?env=${encodeURIComponent(env)}` : ""}`,
    title,
  );
  return page.data ? <ProjectSettings key={page.data.environment.id} section={section} {...page.data} /> : page.state;
}
