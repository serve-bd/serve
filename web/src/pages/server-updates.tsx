import type * as React from "react";
import { UpdatesView } from "@/app/(app)/servers/[serverId]/updates/updates-view";
import { useServerApi } from "../server-frame";
import { usePage } from "../use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof UpdatesView>>(useServerApi().page("updates"), "OS updates");
  return page.data ? <UpdatesView {...page.data} /> : page.state;
}
