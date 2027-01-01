import type * as React from "react";
import { ServerServices } from "@/app/(app)/servers/[serverId]/services/server-services";
import { useServerApi } from "../server-frame";
import { usePage } from "../use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof ServerServices>>(useServerApi().page("services"), "Services");
  return page.data ? <ServerServices {...page.data} /> : page.state;
}
