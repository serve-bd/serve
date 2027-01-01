import * as React from "react";
import { showError } from "@/hooks/use-action";
import { useRouter } from "@/lib/navigation";
import { ArrowLeft, Loader2, RotateCw } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, CardBody, CardFooter, CardHeader } from "@/components/ui/misc";
import { newJoinCommand } from "@/actions/tunnel";
import { useNow } from "@/hooks/use-client";
import { JoinCommand } from "@/components/tunnel-join";
import { TailscaleJoinCommand } from "@/components/tailscale-join";
import { tailscaleJoinCommand } from "@/actions/tailscale";
import { getServerProgress } from "@/actions/servers-ui";
import { ServerSetupProgress, FinishAction } from "./setup-progress";

export type Key = { id: string; name: string; publicKey: string; fingerprint: string };

export type KeyMode = "existing" | "generate" | "import";

export type Tailnet = { id: string; name: string };

export function ConnectStep({ serverId, name, onBack, onFinished }: { serverId: string; name: string; onBack: () => void; onFinished?: () => void }) {
  const [ready, setReady] = React.useState(false);
  return (
    <Card>
      <CardHeader title={`Connecting to ${name || "the server"}`} description={<>SSH access and Docker are checked, its data directory is prepared and the proxy is started.</>} />
      <CardBody className="py-5">
        <ServerSetupProgress serverId={serverId} onReady={() => setReady(true)} />
      </CardBody>
      <CardFooter className="justify-between">
        <Button variant="ghost" onClick={onBack} disabled={ready}>
          <ArrowLeft /> Change key or connection
        </Button>
        <FinishAction serverId={serverId} ready={ready} onFinished={onFinished} />
      </CardFooter>
    </Card>
  );
}

/** Waits for a server that connects out to run its join command, then follows its setup. */
export function JoinStep(props: { serverId: string; name: string; command: string; expiresAt: string; user: string; address: string; port: number; onFinished?: () => void }) {
  const router = useRouter();
  // A command works for 24 hours: after that the page offers a new one instead of waiting forever.
  const [join, setJoin] = React.useState({ command: props.command, expiresAt: props.expiresAt });
  const [renewing, setRenewing] = React.useState(false);
  const now = useNow();
  const expired = now !== null && now > new Date(join.expiresAt).getTime();
  const [connected, setConnected] = React.useState(false);
  const [ready, setReady] = React.useState(false);
  React.useEffect(() => {
    if (connected) return;
    let stop = false;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      const res = await getServerProgress(props.serverId);
      if (stop) return;
      // Connected (or already past waiting): the setup log takes over.
      if (res.ok && (res.data.tunnel?.connectedAt || res.data.status !== "pending")) {
        setConnected(true);
        router.refresh();
        return;
      }
      timer = setTimeout(poll, 2000);
    };
    void poll();
    return () => {
      stop = true;
      clearTimeout(timer);
    };
  }, [connected, props.serverId, router]);
  return (
    <Card>
      <CardHeader
        title={connected ? `Setting up ${props.name}` : `Connect ${props.name}`}
        description={
          connected ? (
            <>Connected through the tunnel. Docker is checked, its data directory is prepared and the proxy is started.</>
          ) : (
            "Run the command on the server. This page moves on by itself when it connects."
          )
        }
      />
      <CardBody className="flex flex-col gap-4 py-5">
        {connected ? (
          <ServerSetupProgress serverId={props.serverId} onReady={() => setReady(true)} />
        ) : (
          <>
            <JoinCommand command={join.command} expiresAt={join.expiresAt} user={props.user} address={props.address} port={props.port} />
            {expired ? (
              <div className="flex flex-wrap items-center gap-3 text-sm text-muted-foreground">
                This command expired.
                <Button
                  size="sm"
                  loading={renewing}
                  onClick={async () => {
                    setRenewing(true);
                    const res = await newJoinCommand(props.serverId, window.location.origin);
                    setRenewing(false);
                    if (!res.ok) return showError(res.error);
                    setJoin(res.data);
                  }}
                >
                  <RotateCw /> New command
                </Button>
              </div>
            ) : (
              <p className="flex items-center gap-2 text-sm text-muted-foreground">
                <Loader2 className="size-4 animate-spin text-info" /> Waiting for {props.name} to connect…
              </p>
            )}
          </>
        )}
      </CardBody>
      <CardFooter className="justify-end">
        <FinishAction serverId={props.serverId} ready={ready} onFinished={props.onFinished} />
      </CardFooter>
    </Card>
  );
}

/** Waits for a server to run its Tailscale join command, then follows its setup. */
export function TailscaleJoinStep(props: {
  serverId: string;
  name: string;
  command: string;
  expiresAt: string;
  user: string;
  tailnet: { id: string; name: string };
  onFinished?: () => void;
}) {
  const router = useRouter();
  const [join, setJoin] = React.useState({ command: props.command, expiresAt: props.expiresAt });
  const [renewing, setRenewing] = React.useState(false);
  const now = useNow();
  const expired = now !== null && now > new Date(join.expiresAt).getTime();
  const [joined, setJoined] = React.useState(false);
  const [ready, setReady] = React.useState(false);
  React.useEffect(() => {
    if (joined) return;
    let stop = false;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      const res = await getServerProgress(props.serverId);
      if (stop) return;
      if (res.ok && (res.data.tailscale?.joined || res.data.status !== "pending")) {
        setJoined(true);
        router.refresh();
        return;
      }
      timer = setTimeout(poll, 2000);
    };
    void poll();
    return () => {
      stop = true;
      clearTimeout(timer);
    };
  }, [joined, props.serverId, router]);
  return (
    <Card>
      <CardHeader
        title={joined ? `Setting up ${props.name}` : `Connect ${props.name}`}
        description={
          joined ? (
            <>In the tailnet. Docker is checked over its Tailscale address, its data directory is prepared and the proxy is started.</>
          ) : (
            "Run the command on the server. This page moves on by itself when it joined the tailnet."
          )
        }
      />
      <CardBody className="flex flex-col gap-4 py-5">
        {joined ? (
          <ServerSetupProgress serverId={props.serverId} onReady={() => setReady(true)} />
        ) : (
          <>
            <TailscaleJoinCommand command={join.command} expiresAt={join.expiresAt} user={props.user} tailnet={props.tailnet.name} />
            {expired ? (
              <div className="flex flex-wrap items-center gap-3 text-sm text-muted-foreground">
                This command expired.
                <Button
                  size="sm"
                  loading={renewing}
                  onClick={async () => {
                    setRenewing(true);
                    const res = await tailscaleJoinCommand(props.serverId, props.tailnet.id, window.location.origin);
                    setRenewing(false);
                    if (!res.ok) return showError(res.error);
                    setJoin(res.data);
                  }}
                >
                  <RotateCw /> New command
                </Button>
              </div>
            ) : (
              <p className="flex items-center gap-2 text-sm text-muted-foreground">
                <Loader2 className="size-4 animate-spin text-info" /> Waiting for {props.name} to join the tailnet…
              </p>
            )}
          </>
        )}
      </CardBody>
      <CardFooter className="justify-end">
        <FinishAction serverId={props.serverId} ready={ready} onFinished={props.onFinished} />
      </CardFooter>
    </Card>
  );
}
