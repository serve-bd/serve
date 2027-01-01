import type * as React from "react";
import { useLocation } from "react-router";
import { Console } from "@/app/(app)/projects/[projectId]/services/[serviceId]/console/console";
import { consoleHints } from "@/app/(app)/projects/[projectId]/services/[serviceId]/console/hints";
import { HostTerminal } from "@/app/(app)/servers/[serverId]/terminal/host-terminal";
import { TerminalPicker, TerminalSwitcher } from "@/app/(app)/terminal/terminal-picker";
import { FileManager } from "@/components/files/file-manager";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { useSearchParams } from "@/lib/navigation";
import { usePage } from "../use-page";

/** /terminal and /files: one place to open a shell or the files of a server or of a service. */
export default function Page() {
  const files = useLocation().pathname === "/files";
  const label = files ? "Files" : "Terminal";
  const search = useSearchParams();
  const page = usePage<{ view: React.ComponentProps<typeof TerminalPicker> }>("/api/app/page/targets", label);
  if (!page.data) return page.state;
  const { servers, services } = page.data.view;
  const server = servers.find((s) => s.id === search.get("server"));
  const service = services.find((s) => s.id === search.get("service"));
  const target = service ?? server;
  if (!target)
    return (
      <>
        <PageHeader title={label} />
        <PageBody>
          <TerminalPicker {...page.data.view} files={files} />
        </PageBody>
      </>
    );
  return (
    <>
      <PageHeader
        breadcrumbs={[
          { label, href: files ? "/files" : "/terminal" },
          ...(service ? [{ label: service.projectName, href: `/projects/${service.projectId}` }, { label: service.environmentName }] : []),
          { label: <TerminalSwitcher files={files} current={target.id} servers={servers} services={services} /> },
        ]}
      />
      <PageBody key={target.id}>
        {service ? (
          files ? (
            <FileManager endpoint={`/api/services/${service.id}/files`} title={service.name} containers={`/api/services/${service.id}/exec`} ownServer={service.serverName} />
          ) : (
            <Console serviceId={service.id} ownServer={service.serverName || "This server"} suggestions={consoleHints(service.engine)} />
          )
        ) : server && files ? (
          <FileManager endpoint={`/api/servers/${server.id}/files`} title={server.name} />
        ) : (
          server && <HostTerminal serverId={server.id} hostname={server.name} user={server.isLocal ? "root" : server.username} />
        )}
      </PageBody>
    </>
  );
}
