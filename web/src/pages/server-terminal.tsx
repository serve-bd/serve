import useSWR from "swr";
import { HostTerminal } from "@/app/(app)/servers/[serverId]/terminal/host-terminal";
import { load } from "../api";
import { useServerApi } from "../server-frame";
import { Loading } from "../states";
import { usePage } from "../use-page";

export default function Page() {
  const api = useServerApi();
  const page = usePage<{ serverId: string; name: string; isLocal: boolean; username: string }>(api.page("access"), "Terminal");
  const hostname = useSWR<string>(page.data ? api.live("hostname") : null, load, { revalidateOnFocus: false });
  if (!page.data) return page.state;
  if (hostname.isLoading) return <Loading />;
  return <HostTerminal serverId={page.data.serverId} hostname={hostname.data ?? page.data.name} user={page.data.isLocal ? "root" : page.data.username} />;
}
