import type * as React from "react";
import { ServerServices } from "@/screens/server/services/server-services";
import { useServerApi } from "@/frames/server";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof ServerServices>>(useServerApi().page("services"), "Services", { keep: true });
  return page.data ? <ServerServices {...page.data} /> : page.state;
}
