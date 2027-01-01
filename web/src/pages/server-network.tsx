import type * as React from "react";
import useSWR from "swr";
import { MeshView } from "@/app/(app)/servers/[serverId]/network/mesh-view";
import { load } from "../api";
import { useServerApi } from "../server-frame";
import { LoadError, Loading } from "../states";
import { usePage } from "../use-page";

type Props = React.ComponentProps<typeof MeshView>;

export default function Page() {
  const api = useServerApi();
  const page = usePage<Omit<Props, "initial">>(api.page("network"), "Private network");
  const mesh = useSWR<Props["initial"]>(page.data ? api.live("mesh") : null, load);
  if (!page.data) return page.state;
  if (!mesh.data) return mesh.error ? <LoadError error={mesh.error} /> : <Loading />;
  return <MeshView {...page.data} initial={mesh.data} />;
}
