import * as React from "react";
import Link from "@/components/link";
import { showError } from "@/hooks/use-action";
import { useRouter } from "@/lib/navigation";
import { ArrowRight, CheckCircle2, Download, Network, RotateCw, Server, TriangleAlert, XCircle } from "lucide-react";
import { Button, buttonVariants } from "@/components/ui/button";
import { LogViewer } from "@/components/log-viewer";
import { validateServer } from "@/actions/servers";
import { TailscaleJoinCommand } from "@/components/tailscale-join";
import { tailscaleJoinCommand } from "@/actions/tailscale";
import { getServerProgress } from "@/actions/servers-ui";
import type { ServerStatus } from "@/lib/api-types";
import { cn } from "@/lib/utils";

type Progress = { status: ServerStatus; statusMessage: string | null; setupLog: string };

/** Live log of the setup job, with the next action for every outcome. */
export function ServerSetupProgress({
  serverId,
  onReady,
  compact,
  rejoin,
}: {
  serverId: string;
  onReady?: () => void;
  compact?: boolean;
  /** Its device left the tailnet: the error offers the join command instead of a retry that cannot work. */
  rejoin?: { tailnetId: string; tailnetName: string; user: string };
}) {
  const [joinCommand, setJoinCommand] = React.useState<{ command: string; expiresAt: string } | null>(null);
  const [joining, setJoining] = React.useState(false);
  const router = useRouter();
  const [progress, setProgress] = React.useState<Progress | null>(null);
  const [tick, setTick] = React.useState(0);
  const [pending, setPending] = React.useState<"retry" | "install" | null>(null);
  const readyRef = React.useRef(onReady);
  React.useLayoutEffect(() => {
    readyRef.current = onReady;
  });

  // biome-ignore lint/correctness/useExhaustiveDependencies: `tick` restarts polling after a retry.
  React.useEffect(() => {
    let stop = false;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      const res = await getServerProgress(serverId);
      if (stop) return;
      if (res.ok) {
        setProgress(res.data);
        if (res.data.status === "ready") {
          readyRef.current?.();
          router.refresh();
          return;
        }
        // "pending": not set up yet (a server that connects out may still be on its way): keep watching.
        if (res.data.status !== "validating" && res.data.status !== "pending") {
          router.refresh();
          return;
        }
      }
      timer = setTimeout(poll, 1500);
    };
    void poll();
    return () => {
      stop = true;
      clearTimeout(timer);
    };
  }, [serverId, tick, router]);

  const rerun = async (installDocker: boolean) => {
    setPending(installDocker ? "install" : "retry");
    const res = await validateServer(serverId, { installDocker });
    setPending(null);
    if (!res.ok) return showError(res.error);
    setProgress((p) => (p ? { ...p, status: "validating", statusMessage: "Queued", setupLog: "" } : p));
    setTick((t) => t + 1);
  };

  // Waiting to be set up counts as in progress, not as a failure.
  const waiting = progress?.status === "pending";
  const status = waiting ? "validating" : (progress?.status ?? "validating");
  const noDocker = /docker is not installed/i.test(progress?.statusMessage ?? "");
  // Ready with a note: the server works, but its proxy could not start.
  const warning = status === "ready" && progress?.statusMessage ? progress.statusMessage : null;
  const lines = (progress?.setupLog ?? "")
    .split("\n")
    .filter((l, i, all) => l || i < all.length - 1)
    .map((text) => ({ text }));

  return (
    <div className="flex flex-col gap-4">
      <div
        className={cn(
          "flex flex-col gap-3 rounded-xl px-3.5 py-3 sm:flex-row sm:items-start",
          warning ? "bg-warn-soft" : status === "ready" ? "bg-ok-soft" : status === "validating" ? "bg-info-soft" : "bg-bad-soft",
        )}
      >
        <div className="flex min-w-0 flex-1 items-start gap-3">
          {warning ? (
            <TriangleAlert className="mt-0.5 size-4 flex-none text-warn" />
          ) : status === "ready" ? (
            <CheckCircle2 className="mt-0.5 size-4 flex-none text-ok" />
          ) : status === "validating" ? (
            <RotateCw className="mt-0.5 size-4 flex-none animate-spin text-info" />
          ) : (
            <XCircle className="mt-0.5 size-4 flex-none text-bad" />
          )}
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            <p className="text-sm font-medium text-fg">
              {warning
                ? "Connected. The server is ready, but its proxy is not running."
                : status === "ready"
                  ? "Connected. The server is ready."
                  : status === "validating"
                    ? waiting
                      ? (progress?.statusMessage ?? "Waiting for the server to connect…")
                      : progress?.statusMessage === "Queued"
                        ? "Waiting for the worker…"
                        : "Connecting and preparing the server…"
                    : noDocker
                      ? "Docker is not installed"
                      : "Could not finish the setup"}
            </p>
            {warning && (
              <p className="text-xs leading-relaxed break-words text-fg-2">
                {warning}{" "}
                <Link href={`/servers/${serverId}/proxy`} className="font-medium text-fg underline underline-offset-2">
                  Change the proxy ports
                </Link>
              </p>
            )}
            {status !== "validating" && status !== "ready" && progress?.statusMessage && (
              <p className="text-xs leading-relaxed break-words text-fg-2">
                {noDocker ? "Docker can be installed with the official script from get.docker.com. It takes a few minutes." : progress.statusMessage}
              </p>
            )}
          </div>
        </div>
        {status !== "validating" && status !== "ready" && (
          <div className="flex flex-none gap-2 pl-7 sm:pl-0">
            {noDocker ? (
              <Button size="xs" variant="primary" loading={pending === "install"} onClick={() => void rerun(true)}>
                <Download /> Install Docker
              </Button>
            ) : rejoin ? (
              <Button
                size="xs"
                variant="primary"
                loading={joining}
                onClick={async () => {
                  setJoining(true);
                  const res = await tailscaleJoinCommand(serverId, rejoin.tailnetId, window.location.origin);
                  setJoining(false);
                  if (res.ok) setJoinCommand(res.data);
                  else showError(res.error);
                }}
              >
                <Network /> {joinCommand ? "New join command" : "Join again"}
              </Button>
            ) : (
              <Button size="xs" loading={pending === "retry"} onClick={() => void rerun(false)}>
                <RotateCw /> Try again
              </Button>
            )}
          </div>
        )}
      </div>
      {rejoin && joinCommand && status !== "validating" && status !== "ready" && (
        <div className="rounded-xl border border-line p-4">
          <p className="mb-3 text-sm leading-relaxed text-fg-2">
            Run this on the server. Log in to it another way first, like SSH at its public address or your provider&apos;s console. It joins the tailnet again and Serve reconnects
            by itself.
          </p>
          <TailscaleJoinCommand command={joinCommand.command} expiresAt={joinCommand.expiresAt} user={rejoin.user} tailnet={rejoin.tailnetName} />
        </div>
      )}
      <LogViewer lines={lines} height={compact ? "min(40vh, 320px)" : "min(46vh, 380px)"} emptyText="Waiting for the setup to start…" filename="server-setup.log" />
    </div>
  );
}

/** The way out of a finished step: Continue when a caller goes on (onboarding), else the server's page. */
export function FinishAction({ serverId, ready, onFinished }: { serverId: string; ready: boolean; onFinished?: () => void }) {
  if (onFinished)
    return (
      <Button variant={ready ? "primary" : "secondary"} onClick={onFinished}>
        {ready ? "Continue" : "Continue while it sets up"} <ArrowRight />
      </Button>
    );
  return (
    <Link href={`/servers/${serverId}`} className={buttonVariants({ variant: ready ? "primary" : "secondary" })}>
      <Server /> {ready ? "Open server" : "Open server page"}
    </Link>
  );
}
