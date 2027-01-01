import * as React from "react";
import { Outlet, useParams } from "react-router";
import useSWR from "swr";
import { ServerFrame } from "@/app/(app)/servers/[serverId]/server-frame";
import { load } from "../api";
import { type ServerFrameAnswer, type ServerHealth, serverFrame, useServerApi } from "../server-frame";
import { LoadError, Loading } from "../states";

/** The header and menu around every page of a server. */
export default function ServerLayout() {
  const { serverId } = useParams();
  const api = useServerApi();
  const frame = useSWR<ServerFrameAnswer>(api.page("frame"), load, { keepPreviousData: false });
  const health = useSWR<ServerHealth>(frame.data?.asksHealth ? api.live("health") : null, load, { keepPreviousData: false });
  if (!frame.data) return frame.error ? <LoadError error={frame.error} /> : <Loading />;
  return (
    <ServerFrame key={serverId} data={serverFrame(frame.data, health.error ? null : health.data)}>
      <React.Suspense fallback={<Loading />}>
        <Outlet />
      </React.Suspense>
    </ServerFrame>
  );
}
