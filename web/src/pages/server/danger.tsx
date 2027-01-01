import { DangerZone, type ServerDetails } from "@/screens/server/server-settings";
import { useServerApi } from "@/frames/server";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<ServerDetails>(useServerApi().page("danger"), "Danger zone");
  return page.data ? <DangerZone server={page.data} /> : page.state;
}
