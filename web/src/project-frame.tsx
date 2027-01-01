import type * as React from "react";
import { PageBody, PageHeader } from "@/components/shell/page-header";

export type ProjectName = { id: string; name: string };

const crumbs = (project: ProjectName) => [
  { label: "Projects", href: "/projects" },
  { label: project.name, href: `/projects/${project.id}` },
];

/** A page about the whole project: ProjectPageShell of src/app. */
export function ProjectFrame({ project, title, children }: { project: ProjectName; title: string; children: React.ReactNode }) {
  return (
    <>
      <PageHeader title={title} breadcrumbs={crumbs(project)} />
      <PageBody className="@container/page">{children}</PageBody>
    </>
  );
}

export { crumbs as projectCrumbs };
