import type * as React from "react";
import { useOutletContext, useParams } from "react-router";
import type { FileManager } from "@/components/files/file-manager";
import type { Permission } from "@/lib/permissions";
import { consoleHints } from "@/app/(app)/projects/[projectId]/services/[serviceId]/console/hints";
import { domainsNav } from "@/app/(app)/projects/[projectId]/services/[serviceId]/domains/domains-nav";
import type { ServiceHeader } from "@/app/(app)/projects/[projectId]/services/[serviceId]/service-header";
import { type SettingsNavInput, settingsGroup, settingsNav } from "@/app/(app)/projects/[projectId]/services/[serviceId]/settings/settings-nav";
import type { ShellData } from "./shell-data";

type HeaderProps = React.ComponentProps<typeof ServiceHeader>;

/** What the server says of an open service. */
export type ServiceFrame = Omit<HeaderProps, "children" | "initialLive" | "subNav"> & {
  menu: { settings: SettingsNavInput; composeServices: string[]; proxy: boolean };
  /** The name of its own server. */
  ownServer: string;
};

/** The header's props: the frame, with the menu this person may use. */
export function headerProps(
  { menu, ownServer: _, ...frame }: ServiceFrame,
  access: { isAdmin: boolean; permissions: Permission[] },
): Omit<HeaderProps, "children" | "initialLive"> {
  const can = (p: Permission) => access.permissions.includes(p);
  const database = frame.service.type === "database";
  return {
    ...frame,
    subNav: {
      ...(can("services.manage") ? { settings: settingsNav(menu.settings).map((s) => ({ ...s, group: settingsGroup(s.id) })) } : {}),
      ...(database ? {} : { domains: domainsNav({ type: frame.service.type, composeServiceCount: menu.composeServices.length, proxy: menu.proxy }) }),
      // A database's backups, importing one and the schedule are pages of their own.
      ...(database && can("databases.backups")
        ? { backups: [{ id: "", label: "Backups" }, ...(access.isAdmin ? [{ id: "import", label: "Import backup" }] : []), { id: "auto", label: "Auto backup" }] }
        : {}),
    },
  };
}

export const tasksProps = (f: ServiceFrame) => ({ serviceId: f.service.id, composeServices: f.service.type === "compose" ? f.menu.composeServices : [] });

export const consoleProps = (f: ServiceFrame, container: string | null) => ({
  serviceId: f.service.id,
  initialTarget: container,
  ownServer: f.ownServer,
  suggestions: consoleHints(f.service.engine),
});

export const filesProps = (f: ServiceFrame): React.ComponentProps<typeof FileManager> => ({
  endpoint: `/api/services/${f.service.id}/files`,
  title: f.service.name,
  containers: `/api/services/${f.service.id}/exec`,
  ownServer: f.ownServer,
});

/** For the pages inside a service's frame. */
export const useService = () => useOutletContext<{ shell: ShellData; frame: ServiceFrame }>();

/** The address of a service's data, from the address of the page. */
export function useServiceApi(path: string) {
  const { projectId = "", serviceId = "" } = useParams();
  return `/api/app/projects/${encodeURIComponent(projectId)}/services/${encodeURIComponent(serviceId)}/${path}`;
}
