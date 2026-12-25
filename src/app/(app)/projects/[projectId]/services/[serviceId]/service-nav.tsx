"use client";

import { SectionPicker } from "@/components/shell/section-picker";
import { useSidebarView } from "@/components/shell/sidebar-view";

export type ServiceNavItem = {
  href: string;
  /** Where it links when that differs from `href` (Settings opens its first section). */
  to?: string;
  label: string;
  icon: React.ComponentType<{ className?: string }>;
  group: "Monitor" | "Work with it" | "Configure";
  count?: number;
  issue?: "bad" | "warn" | null;
  active: boolean;
  /** Its own pages (Settings' sections, Backups' pages): listed under it while it is open. */
  sub?: SubPage[];
};

/** `group`: a heading in the drill-down list (Settings); sub-pages without groups nest under their page (Backups). */
export type SubPage = { href: string; label: string; active: boolean; danger?: boolean; group?: string };

const GROUPS = ["Monitor", "Work with it", "Configure"] as const;

/**
 * The service's menu in the sidebar, in three groups. Settings' sections are a level of their own
 * (with the way back on top); Backups' few pages nest under it.
 */
export function useServiceSidebar({ items, base, name, projectHref }: { items: ServiceNavItem[]; base: string; name: string; projectHref: string }) {
  const drilled = items.find((i) => i.active && i.sub?.some((s) => s.group));
  const sections = drilled?.sub ?? [];
  useSidebarView(
    drilled
      ? {
          id: drilled.href,
          depth: 3,
          root: base,
          back: { href: base, label: "Back to service" },
          title: drilled.label,
          groups: [...new Set(sections.map((s) => s.group ?? ""))].map((g) => ({
            title: g || undefined,
            items: sections.filter((s) => (s.group ?? "") === g).map(({ href, label, active, danger }) => ({ href, label, active, danger })),
          })),
        }
      : {
          id: base,
          depth: 2,
          root: base,
          back: { href: projectHref, label: "Back to project" },
          title: name,
          groups: GROUPS.map((group) => ({
            title: group,
            items: items.filter((i) => i.group === group).map((i) => ({ ...i, href: i.to ?? i.href, icon: <i.icon /> })),
          })).filter((g) => g.items.length),
        },
  );
}

/** Narrow screens: one button with the current page that opens every page, the open page's own pages included. */
export function ServicePicker({ items }: { items: ServiceNavItem[] }) {
  const open = items.find((i) => i.active && i.sub?.length);
  return (
    <SectionPicker
      className="lg:hidden"
      groups={[
        ...GROUPS.map((group) => ({
          title: group,
          items: items.filter((i) => i.group === group && i !== open).map((i) => ({ href: i.to ?? i.href, label: i.label, active: i.active, warn: !!i.issue })),
        })).filter((g) => g.items.length),
        ...[...new Set((open?.sub ?? []).map((s) => s.group ?? ""))].map((g) => ({
          title: g ? `${open!.label} · ${g}` : open!.label,
          items: (open?.sub ?? []).filter((s) => (s.group ?? "") === g),
        })),
      ]}
    />
  );
}
