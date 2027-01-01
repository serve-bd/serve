import type * as React from "react";
import useSWR from "swr";
import { DomainsManager } from "@/app/(app)/projects/[projectId]/services/[serviceId]/domains/domains-manager";
import { domainsNav } from "@/app/(app)/projects/[projectId]/services/[serviceId]/domains/domains-nav";
import { PortsCard } from "@/app/(app)/projects/[projectId]/services/[serviceId]/domains/ports-card";
import { ProxyConfigCard } from "@/app/(app)/projects/[projectId]/services/[serviceId]/domains/proxy-config-card";
import { ProxyOptionsCard, type ProxySection } from "@/app/(app)/projects/[projectId]/services/[serviceId]/domains/proxy-options-card";
import { PageBody } from "@/components/shell/page-header";
import { load } from "../api";
import { useService, useServiceApi } from "../service-frame";
import { useSearchParams } from "@/lib/navigation";
import { LoadError, Loading } from "../states";
import { usePage } from "../use-page";

type Manager = React.ComponentProps<typeof DomainsManager>;
type Ports = React.ComponentProps<typeof PortsCard>;
type Config = React.ComponentProps<typeof ProxyConfigCard>;
type Data = {
  manager: Omit<Manager, "proxyState" | "proxyPorts">;
  ports: Omit<Ports, "busy" | "listening">;
  options: Omit<React.ComponentProps<typeof ProxyOptionsCard>, "only">;
  config: Omit<Config, "generated"> | null;
};
/** What only the running server knows. */
type Live = Pick<Manager, "proxyState" | "proxyPorts"> & Pick<Ports, "busy" | "listening"> & Pick<Config, "generated">;

/** One section at a time, picked under Domains & ports in the service's menu. */
export default function Page() {
  const { frame } = useService();
  const asked = useSearchParams().get("section");
  const page = usePage<Data>(useServiceApi("domains"), "Domains & ports");
  const live = useSWR<Live>(`/api/app/domains/${frame.service.id}`, load);
  if (!page.data) return page.state;
  if (!live.data) return live.error ? <LoadError error={live.error} /> : <Loading />;
  const { manager, ports, options, config } = page.data;
  const { proxyState, proxyPorts, busy, listening, generated } = live.data;
  const nav = domainsNav({ type: frame.service.type, composeServiceCount: frame.menu.composeServices.length, proxy: frame.menu.proxy });
  const section = nav.find((n) => n.id === asked)?.id ?? "domains";
  return (
    <PageBody>
      <div className="flex flex-col gap-6">
        {section === "domains" && <DomainsManager {...manager} proxyState={proxyState} proxyPorts={proxyPorts} />}
        {section === "ports" && <PortsCard key={JSON.stringify(ports.initial)} {...ports} busy={busy} listening={listening} />}
        {section !== "domains" && section !== "ports" && <ProxyOptionsCard key={JSON.stringify(options.initial)} {...options} only={section as ProxySection} />}
        {section === "proxy" && config && <ProxyConfigCard key={`${config.kind}:${config.custom ?? ""}:${generated ?? ""}`} {...config} generated={generated} />}
      </div>
    </PageBody>
  );
}
