import type * as React from "react";
import { DomainSettings } from "@/screens/server/domains/domain-settings";
import { useServerApi } from "@/frames/server";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof DomainSettings>>(useServerApi().page("domains"), "Domains");
  return page.data ? <DomainSettings {...page.data} /> : page.state;
}
