import type * as React from "react";
import { AlertsView } from "@/app/(app)/servers/[serverId]/alerts/alerts-view";
import { useServerApi } from "../server-frame";
import { usePage } from "../use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof AlertsView>>(useServerApi().page("alerts"), "Alerts");
  return page.data ? <AlertsView {...page.data} /> : page.state;
}
