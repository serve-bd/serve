import type * as React from "react";
import { ServerMetrics } from "@/app/(app)/servers/[serverId]/metrics/server-metrics";
import { MetricsCard } from "@/app/(app)/servers/[serverId]/server-settings";
import { Card, EmptyState } from "@/components/ui/misc";
import { useServerApi } from "../server-frame";
import { usePage } from "../use-page";

type Data = React.ComponentProps<typeof MetricsCard> & { manage: boolean };

export default function Page() {
  const page = usePage<Data>(useServerApi().page("metrics"), "Metrics");
  if (!page.data) return page.state;
  const { manage, ...card } = page.data;
  return (
    <div className="flex flex-col gap-6">
      {card.enabled ? (
        <ServerMetrics serverId={card.serverId} retentionHours={card.hours} canManage={manage} />
      ) : (
        <Card>
          <EmptyState
            title="Metrics are off"
            description={manage ? "Turn them on below to see CPU, memory and disk of this server and its services." : "An admin of this server can turn them on."}
          />
        </Card>
      )}
      {manage && <MetricsCard {...card} />}
    </div>
  );
}
