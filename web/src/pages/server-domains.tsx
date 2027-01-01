import type * as React from "react";
import { DomainSettings } from "@/app/(app)/servers/[serverId]/domains/domain-settings";
import { useServerApi } from "../server-frame";
import { usePage } from "../use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof DomainSettings>>(useServerApi().page("domains"), "Domains");
  return page.data ? <DomainSettings {...page.data} /> : page.state;
}
