import type * as React from "react";
import { UpdatesView } from "@/screens/server/updates/updates-view";
import { useServerApi } from "@/frames/server";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof UpdatesView>>(useServerApi().page("updates"), "OS updates");
  return page.data ? <UpdatesView {...page.data} /> : page.state;
}
