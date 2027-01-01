import { DangerZone, type ServerDetails } from "@/app/(app)/servers/[serverId]/server-settings";
import { useServerApi } from "../server-frame";
import { usePage } from "../use-page";

export default function Page() {
  const page = usePage<ServerDetails>(useServerApi().page("danger"), "Danger zone");
  return page.data ? <DangerZone server={page.data} /> : page.state;
}
