import type * as React from "react";
import { UpdatesView } from "@/app/(app)/settings/updates/updates-view";
import { usePage } from "../use-page";

export default function Page() {
  const page = usePage<{ view: React.ComponentProps<typeof UpdatesView> }>("/api/app/page/updates", "Updates");
  return page.data ? <UpdatesView {...page.data.view} /> : page.state;
}
