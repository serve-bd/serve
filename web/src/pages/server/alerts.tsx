import type * as React from "react";
import { AlertsView } from "@/screens/server/alerts/alerts-view";
import { useServerApi } from "@/frames/server";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof AlertsView>>(useServerApi().page("alerts"), "Alerts");
  return page.data ? <AlertsView {...page.data} /> : page.state;
}
