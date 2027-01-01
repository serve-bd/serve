import { Outlet, useParams } from "react-router";
import { SectionNavPicker } from "@/components/shell/section-nav";
import { PageHeader } from "@/components/shell/page-header";
import { projectCrumbs } from "@/frames/project";
import { useShell } from "@/frames/shell-data";
import { Framed } from "@/lib/page/states";

/** The frame of a project's settings. */
export default function ProjectSettingsLayout() {
  const { projectId = "" } = useParams();
  const shell = useShell();
  const project = shell.projects.find((p) => p.id === projectId);
  const base = `/projects/${projectId}/settings`;
  return (
    <>
      <PageHeader title="Settings" breadcrumbs={project && projectCrumbs(project)} />
      <div className="mx-auto flex w-full max-w-[1200px] flex-col gap-6 px-4 pt-4 pb-16 sm:px-8 lg:flex-row lg:gap-10 lg:pt-6">
        <SectionNavPicker
          groups={[
            {
              items: [
                { href: base, label: "General", icon: "Settings2", exact: true },
                { href: `${base}/variables`, label: "Shared variables", icon: "Variable" },
                { href: `${base}/environments`, label: "Environments", icon: "Layers3" },
                { href: `${base}/deploys`, label: "Deploy rules", icon: "ShieldCheck" },
                { href: `${base}/danger`, label: "Danger zone", icon: "TriangleAlert", danger: true },
              ],
            },
          ]}
        />
        {/* Sections size their columns by this area, not the window: the menu beside it takes room. */}
        <div className="@container/page flex min-w-0 flex-1 flex-col gap-6">
          <Framed>
            <Outlet context={shell} />
          </Framed>
        </div>
      </div>
    </>
  );
}
