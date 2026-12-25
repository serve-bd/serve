"use client";

import type * as React from "react";
import { usePathname, useSearchParams } from "next/navigation";
import { Layers3, LayoutDashboard, Settings2, ShieldCheck, Variable } from "lucide-react";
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
      { items: [page("", "Services", <LayoutDashboard />)] },
      ...(can("projects.manage")
        ? [
            {
              title: "Settings",
              items: [
                page("/settings", "General", <Settings2 />),
                page("/settings/variables", "Shared variables", <Variable />),
                page("/settings/environments", "Environments", <Layers3 />),
                page("/settings/deploys", "Deploys", <ShieldCheck />),
              ],
            },
          ]
        : []),
    ],
  });
  return null;
}
