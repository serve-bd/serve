import type * as React from "react";
import { type DashboardData, renderWidget } from "@/app/(app)/_components/widgets";
import { renderMore } from "@/app/(app)/_components/widgets-more";
import { allWidgets, type DashboardLayout, newWidget, type WidgetType } from "@/lib/dashboard";
import type { WidgetData } from "@/lib/api-types";

/** The answer of the server, with dates as the widgets take them. */
const revive = (data: WidgetData): WidgetData => ({
  ...data,
  certificates: data.certificates?.map((c) => ({ ...c, expiresAt: c.expiresAt && new Date(c.expiresAt) })),
});

export type OverviewData = { layout: DashboardLayout; data: DashboardData };

/** What the overview shows: each widget of the member's layout, drawn. */
export function overviewProps({ layout, data }: OverviewData) {
  const { projects, servers } = data;
  const full = { ...data, more: revive(data.more) };
  return {
    initial: layout,
    nodes: Object.fromEntries(allWidgets(layout).map((w) => [w.id, renderWidget(w, full) ?? null])),
    projects: projects.map((p) => ({ id: p.id, name: p.name })),
    services: projects.flatMap((p) => p.services.map((s) => ({ id: s.id, name: `${s.name} in ${p.name}` }))),
    servers: servers.map((s) => ({ id: s.id, name: s.name })),
  };
}

/** Widgets about one project, whole lists. `title`: for a page of one, whose name the page has already. */
export function projectNodes<T extends WidgetType>(data: WidgetData, types: T[], title?: string) {
  const full = revive(data);
  return Object.fromEntries(types.map((type) => [type, renderMore({ ...newWidget(type), id: type, title }, full, Number.POSITIVE_INFINITY)])) as Record<T, React.ReactNode>;
}
