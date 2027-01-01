import type * as React from "react";
import { useParams } from "react-router";
import useSWR from "swr";
import { ProxyOptionsCard } from "@/app/(app)/projects/[projectId]/services/[serviceId]/domains/proxy-options-card";
import { PublicAccess } from "@/app/(app)/projects/[projectId]/services/[serviceId]/settings/public-access";
import { ServiceSettings } from "@/app/(app)/projects/[projectId]/services/[serviceId]/settings/service-settings";
import { PageBody } from "@/components/shell/page-header";
import { load } from "../api";
import { useServiceApi } from "../service-frame";
import { usePage } from "../use-page";

type Access = React.ComponentProps<typeof PublicAccess>;
type Data = {
  settings?: React.ComponentProps<typeof ServiceSettings>;
  options?: Omit<React.ComponentProps<typeof ProxyOptionsCard>, "only">;
  access?: Omit<Access, "view"> & { view: Omit<Access["view"], "viewerIp"> };
};

export default function Page() {
  const { section = "" } = useParams();
  const label = section.charAt(0).toUpperCase() + section.slice(1).replace(/-/g, " ");
  const page = usePage<Data>(useServiceApi(`settings/${encodeURIComponent(section)}`), `${label} · Settings`);
  // Offered for allow lists.
  const { data: visitor } = useSWR<{ ip: string | null }>(page.data?.access ? "/api/app/visitor" : null, load, { revalidateOnFocus: false });
  if (!page.data) return page.state;
  const { settings, options, access } = page.data;
  return (
    <PageBody>
      {settings && <ServiceSettings {...settings} />}
      {options && <ProxyOptionsCard key={JSON.stringify(options.initial)} {...options} only="access" />}
      {access && <PublicAccess {...access} view={{ ...access.view, viewerIp: visitor?.ip ?? null }} />}
    </PageBody>
  );
}
