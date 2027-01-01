import type * as React from "react";
import { AccessCard } from "@/app/(app)/servers/[serverId]/server-settings";
import { useServerApi } from "../server-frame";
import { usePage } from "../use-page";

/** Root admins share a server; its owner reads who deploys to it. */
type Data = React.ComponentProps<typeof AccessCard> | { organization: string };

export default function Page() {
  const page = usePage<Data>(useServerApi().page("sharing"), "Sharing");
  if (!page.data) return page.state;
  if ("organization" in page.data)
    return (
      <p className="px-1 text-sm text-muted-foreground">
        This server belongs to {page.data.organization}. Only this organization deploys to it, unless a Root admin shares it with another one.
      </p>
    );
  return (
    <div className="flex min-w-0 flex-1 flex-col gap-6">
      <AccessCard {...page.data} />
    </div>
  );
}
