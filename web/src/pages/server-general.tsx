import type * as React from "react";
import useSWR from "swr";
import { ServerOverview } from "@/app/(app)/servers/[serverId]/general";
import { ConnectionSettings, ValidationCard, type ServerDetails } from "@/app/(app)/servers/[serverId]/server-settings";
import { TailscaleCard } from "@/app/(app)/servers/[serverId]/tailscale-card";
import { TunnelCard } from "@/app/(app)/servers/[serverId]/tunnel-card";
import { load } from "../api";
import { useServerApi } from "../server-frame";
import { usePage } from "../use-page";

type Overview = React.ComponentProps<typeof ServerOverview>;
type Tailscale = React.ComponentProps<typeof TailscaleCard>;
type Data =
  | {
      details: ServerDetails;
      keys: React.ComponentProps<typeof ConnectionSettings>["keys"];
      rejoin: React.ComponentProps<typeof ValidationCard>["rejoin"] | null;
      tunnel: React.ComponentProps<typeof TunnelCard>["tunnel"] | null;
      tailnets: Tailscale["tailnets"] | null;
      hasTailscale: boolean;
    }
  /** Seen read-only: nothing about how it is reached or set up. */
  | { isAdmin: boolean };

export default function Page() {
  const api = useServerApi();
  const page = usePage<Data>(api.page("general"), "Server");
  const managed = page.data && "details" in page.data ? page.data : null;
  const reachable = managed ? managed.details.isLocal || managed.details.status === "ready" : !!page.data;
  const overview = useSWR<Overview | null>(reachable ? api.live("overview") : null, load);
  const tailscale = useSWR<Tailscale["view"]>(managed?.tailnets && managed.hasTailscale ? api.live("tailscale") : null, load);
  if (!page.data) return page.state;
  const shown = overview.data && <ServerOverview {...overview.data} />;
  if (!managed)
    return (
      <>
        {shown}
        <p className="px-1 text-sm leading-relaxed text-muted-foreground">
          {"isAdmin" in page.data && page.data.isAdmin
            ? "Your organization deploys here and may add this server to its private networks. Its settings, terminal and cleanup stay with the organization that owns it."
            : "You can see how this server is doing. Admins of your organization choose which services run here."}
        </p>
      </>
    );
  const { details, keys, rejoin, tunnel, tailnets } = managed;
  return (
    <>
      {shown}
      {!details.isLocal && <ValidationCard server={details} rejoin={rejoin ?? undefined} />}
      {tunnel ? <TunnelCard serverId={details.id} user={details.username} sshPort={details.port} tunnel={tunnel} /> : <ConnectionSettings server={details} keys={keys} />}
      {tailnets && !tailscale.isLoading && (
        <TailscaleCard
          server={{ id: details.id, name: details.name, isLocal: details.isLocal, ready: details.status === "ready", user: details.username }}
          view={tailscale.data ?? null}
          tailnets={tailnets}
        />
      )}
    </>
  );
}
