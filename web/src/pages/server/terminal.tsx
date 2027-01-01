import useSWR from "swr";
import { HostTerminal } from "@/screens/server/terminal/host-terminal";
import { load } from "@/lib/page/load";
import { useServerApi } from "@/frames/server";
import { Loading } from "@/lib/page/states";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const api = useServerApi();
  const page = usePage<{ serverId: string; name: string; isLocal: boolean; username: string }>(api.page("access"), "Terminal");
  const hostname = useSWR<string>(page.data ? api.live("hostname") : null, load, { revalidateOnFocus: false });
  if (!page.data) return page.state;
  if (hostname.isLoading) return <Loading />;
  return <HostTerminal serverId={page.data.serverId} hostname={hostname.data ?? page.data.name} user={page.data.isLocal ? "root" : page.data.username} />;
}
