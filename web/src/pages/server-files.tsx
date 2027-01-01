import { FileManager } from "@/components/files/file-manager";
import { useServerApi } from "../server-frame";
import { usePage } from "../use-page";

export default function Page() {
  const page = usePage<{ serverId: string; name: string }>(useServerApi().page("access"), "Files");
  return page.data ? <FileManager endpoint={`/api/servers/${page.data.serverId}/files`} title={page.data.name} /> : page.state;
}
