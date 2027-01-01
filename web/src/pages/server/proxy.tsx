import useSWR from "swr";
import type { proxyPageData } from "@/lib/api-types";
import { ProxyPortsCard } from "@/screens/server/proxy/proxy-ports";
import { ProxyView } from "@/screens/server/proxy/proxy-view";
import { Card, EmptyState } from "@/components/ui/misc";
import { load } from "@/lib/page/load";
import { useServerApi } from "@/frames/server";
import { Loading } from "@/lib/page/states";
import { usePage } from "@/lib/page/use-page";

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
