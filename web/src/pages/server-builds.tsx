import type * as React from "react";
import { BuildsCard, DeploymentsCard } from "@/app/(app)/servers/[serverId]/server-settings";
import { useServerApi } from "../server-frame";
import { usePage } from "../use-page";

type Data = { serverId: string; builds: React.ComponentProps<typeof BuildsCard>["limits"]; deployments: React.ComponentProps<typeof DeploymentsCard>["limits"] };

export default function Page() {
  const page = usePage<Data>(useServerApi().page("builds"), "Builds & deploys");
  if (!page.data) return page.state;
  return (
    <div className="flex min-w-0 flex-1 flex-col gap-6">
      <BuildsCard serverId={page.data.serverId} limits={page.data.builds} />
      <DeploymentsCard serverId={page.data.serverId} limits={page.data.deployments} />
    </div>
  );
}
