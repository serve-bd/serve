import type * as React from "react";
import useSWR from "swr";
import { ResourcesView } from "@/app/(app)/servers/[serverId]/resources/resources-view";
import { Card, EmptyState } from "@/components/ui/misc";
import { load } from "../api";
import { useServerApi } from "../server-frame";
import { Loading } from "../states";
import { usePage } from "../use-page";

export default function Page() {
  const api = useServerApi();
  const page = usePage<{ serverId: string; canMove: boolean }>(api.page("access"), "Resources");
  const live = useSWR<Pick<React.ComponentProps<typeof ResourcesView>, "containers" | "summary"> | null>(page.data ? api.live("resources") : null, load);
  if (!page.data) return page.state;
  if (live.isLoading) return <Loading />;
  if (!live.data)
    return (
      <Card>
        <EmptyState title="Docker is not reachable" description="Validate the server connection on the General page, then come back." />
      </Card>
    );
  return <ResourcesView serverId={page.data.serverId} {...live.data} canMove={page.data.canMove} />;
}
