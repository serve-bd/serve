import type * as React from "react";
import { PrivateNetworks } from "@/screens/private-networks/private-networks";
import { useSearchParams } from "@/lib/navigation";
import { usePage } from "@/lib/page/use-page";

export default function PrivateNetworksPage() {
  const asked = useSearchParams().get("view");
  const page = usePage<Omit<React.ComponentProps<typeof PrivateNetworks>, "view">>("/api/app/private-networks", "Private networks");
  if (!page.data) return page.state;
  // The address wins, then the choice from last time.
  const view = asked ?? /(?:^|; )serve-networks-view=([^;]*)/.exec(document.cookie)?.[1];
  return <PrivateNetworks view={view === "canvas" ? "canvas" : "list"} {...page.data} />;
}
