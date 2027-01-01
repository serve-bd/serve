import type * as React from "react";
import { usePathname, useSearchParams } from "@/lib/navigation";
import {
  Activity,
  ArchiveRestore,
  CalendarClock,
  ChartLine,
  Globe,
  HeartPulse,
  Layers3,
  LayoutDashboard,
  Rocket,
  Settings2,
  ShieldCheck,
  TriangleAlert,
  Variable,
} from "lucide-react";
import { useCan } from "@/components/permissions";
import { useSidebarView } from "@/components/shell/sidebar-view";

/** The project's pages in the sidebar. The links keep the open environment. */
export function ProjectSidebar({ projectId }: { projectId: string }) {
  const pathname = usePathname();
  const env = useSearchParams().get("env");
  const can = useCan();
  const base = `/projects/${projectId}`;
  const page = (path: string, label: string, icon: React.ReactNode) => ({
    href: `${base}${path}${env ? `?env=${encodeURIComponent(env)}` : ""}`,
    label,
    icon,
    active: pathname === `${base}${path}`,
  });
  useSidebarView({
    id: base,
    depth: 1,
    root: base,
    back: { href: "/projects", label: "All projects" },
    title: "Project",
    groups: [
      { items: [page("", "Services", <LayoutDashboard />), page("/deployments", "Deployments", <Rocket />), page("/domains", "Domains", <Globe />)] },
      {
        title: "Monitor",
        items: [
          page("/uptime", "Uptime", <HeartPulse />),
          page("/usage", "Usage", <ChartLine />),
          ...(can("databases.backups") ? [page("/backups", "Backups", <ArchiveRestore />)] : []),
          page("/tasks", "Scheduled tasks", <CalendarClock />),
          page("/activity", "Activity", <Activity />),
        ],
      },
      ...(can("projects.manage")
        ? [
            {
              title: "Settings",
              items: [
                page("/settings", "General", <Settings2 />),
                page("/settings/variables", "Shared variables", <Variable />),
                page("/settings/environments", "Environments", <Layers3 />),
                page("/settings/deploys", "Deploy rules", <ShieldCheck />),
                { ...page("/settings/danger", "Danger zone", <TriangleAlert />), danger: true },
              ],
            },
          ]
        : []),
    ],
  });
  return null;
}
