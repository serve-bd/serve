import useSWR from "swr";
import type { proxyPageData } from "@/lib/api-types";
import { ProxyPortsCard } from "@/app/(app)/servers/[serverId]/proxy/proxy-ports";
import { ProxyView } from "@/app/(app)/servers/[serverId]/proxy/proxy-view";
import { Card, EmptyState } from "@/components/ui/misc";
import { load } from "../api";
import { useServerApi } from "../server-frame";
import { Loading } from "../states";
import { usePage } from "../use-page";

export default function Page() {
  const api = useServerApi();
  const page = usePage<{ serverId: string; isLocal: boolean }>(api.page("access"), "Proxy");
  const live = useSWR<Awaited<ReturnType<typeof proxyPageData>>>(page.data ? api.live("proxy") : null, load);
  if (!page.data) return page.state;
  if (live.isLoading) return <Loading />;
  const { serverId, isLocal } = page.data;
  if (!live.data)
    return (
      <Card>
        <EmptyState title="The proxy is not reachable" description={isLocal ? "Docker did not answer." : "Validate the server connection on the General page, then come back."} />
      </Card>
    );
  const { ports, ...view } = live.data;
  return <ProxyView {...view} portsCard={<ProxyPortsCard serverId={serverId} isLocal={isLocal} ports={ports} />} />;
}
