"use client";

import type { DnsProvider } from "@/lib/dns-providers";
import * as React from "react";
import { useRouter } from "@/hooks/use-router";
import { Check, Info, Loader2, Play, Power, RefreshCw, RotateCw, Square, TriangleAlert, Unplug, Wrench } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, CardBody, CardFooter, CardHeader, EmptyState, TimeAgo, Copyable } from "@/components/ui/misc";
import { Led } from "@/components/ui/status";
import { CodeEditor } from "@/components/code-editor";
import { useConfirm } from "@/components/ui/confirm";
import { LogViewer, type LogLine } from "@/components/log-viewer";
import { useAction } from "@/hooks/use-action";
import { getProxyLogs, rebuildProxyNow, reloadProxyNow, restartProxyNow, saveProxyCustomConfig, startProxyNow, stopProxyNow } from "@/server/actions/server-proxy";
import { proxyLabels, type CaddySettings, type NginxSettings, type ProxyDefaults, type ProxyFile, type ProxyKind, type ProxySwitchState } from "@/server/proxy/config";
import { ProxyPicker } from "./proxy-picker";
import { CaddySettingsCard, NginxSettingsCard, TraefikSettingsCard, type TraefikSettingsView } from "./proxy-settings";
import { BuiltInDefaultsCard, DynamicConfigsCard, ProxyContainerCard, type ContainerView, type ManagedFile } from "./dynamic-configs";
import { cn } from "@/lib/utils";
import type { TrustedProxies } from "@/lib/trusted-proxies";
import type { ProxyChange } from "@/server/proxy/history";
import { ProxyHistoryCard } from "./proxy-history";
import { VisitorIpCard } from "./visitor-ip";

/** A switch counts as running only for a while, so a crashed worker does not lock the page. */
const isSwitching = (s: ProxySwitchState | null) => s?.state === "running" && Date.now() - new Date(s.startedAt).getTime() < 10 * 60_000;

export function ProxyView({
  serverId,
  status,
  test,
  customConfig,
  maxBodySize,
  files,
  kind,
  stopped,
  switchState,
  settings,
  acmeEmail,
  cloudflareAccounts,
  customFiles,
  defaults,
  container,
  defaultImage,
  definition,
  portsCard,
  trustedProxies,
  changes,
}: {
  serverId: string;
  status: { running: boolean; exists: boolean; image: string; kind: ProxyKind | null; startedAt: string | null; container: string; ports: { http: number; https: number } };
  test: { ok: boolean; output: string; state: "ok" | "failed" | "unavailable" };
  customConfig: string | null;
  maxBodySize: string;
  files: ManagedFile[];
  customFiles: ProxyFile[];
  defaults: Required<ProxyDefaults>;
  container: ContainerView;
  defaultImage: string;
  definition: string | null;
  kind: ProxyKind;
  stopped: boolean;
  switchState: ProxySwitchState | null;
  settings: { nginx: NginxSettings; caddy: CaddySettings; traefik: TraefikSettingsView };
  acmeEmail: string | null;
  cloudflareAccounts: { id: string; name: string; provider: DnsProvider }[];
  /** Host ports card, rendered under the status. */
  portsCard?: React.ReactNode;
  trustedProxies: TrustedProxies | null;
  /** Changes of the settings, newest first. */
  changes: ProxyChange[];
}) {
  const confirm = useConfirm();
  const [live, setLive] = React.useState<ProxySwitchState | null>(switchState);
  const switching = isSwitching(live);
  // The title follows the container that actually runs (it lags behind while a switch is in progress).
  const shown: ProxyKind = status.kind ?? kind;
  const label = proxyLabels[shown];
  const busy = switching || stopped;
  const reload = useAction(() => reloadProxyNow(serverId), { result: "Proxy reloaded" });
  const restart = useAction(() => restartProxyNow(serverId));
  const rebuild = useAction(() => rebuildProxyNow(serverId));
  const stop = useAction(() => stopProxyNow(serverId));
  const start = useAction(() => startProxyNow(serverId));

  return (
    <>
      <ProxyPicker serverId={serverId} kind={kind} switchState={switchState} stopped={stopped} onLiveChange={setLive} />
      {kind === "none" && !switching && (
        <Card>
          <EmptyState
            icon={<Unplug />}
            title="No proxy on this server"
            description={<>No reverse proxy runs here, so domains and certificates are not served. Reach services on their published ports or put your own proxy in front.</>}
          />
        </Card>
      )}
      {kind !== "none" && !switching && stopped && (
        <div className="flex flex-wrap items-center gap-3 rounded-xl border border-warn/25 bg-warn-soft px-5 py-4">
          <Square className="size-4 flex-none text-warn" />
          <p className="min-w-0 flex-1 text-sm text-fg-2">
            <span className="font-medium text-fg">The proxy is stopped.</span> Every site on this server is offline. It does not start again on its own.
          </p>
          <Button size="sm" variant="primary" onClick={() => start.run()} loading={start.pending}>
            <Play /> Start proxy
          </Button>
        </div>
      )}
      {(kind !== "none" || switching) && (
        <Card>
          <CardHeader
            title={switching && live ? `Switching to ${proxyLabels[live.to]}…` : `${label} proxy`}
            description={
              switching
                ? "The proxy container is being replaced. Actions are available again when the switch ends."
                : "Routes every domain on this server to its app and serves TLS."
            }
            actions={
              <div className="flex flex-wrap gap-2">
                <Button size="sm" onClick={() => reload.run()} loading={reload.pending} disabled={!status.running || switching}>
                  <RefreshCw /> Reload
                </Button>
                <Button
                  size="sm"
                  disabled={busy}
                  onClick={async () => {
                    if (
                      await confirm({
                        title: "Restart the proxy?",
                        description: `Every site is unreachable for a few seconds while ${label} restarts. Reload is usually enough.`,
                        confirmLabel: "Restart",
                      })
                    )
                      restart.run();
                  }}
                  loading={restart.pending}
                >
                  <Power /> Restart
                </Button>
                {!stopped && (
                  <Button
                    size="sm"
                    variant="danger-ghost"
                    disabled={switching}
                    onClick={async () => {
                      if (
                        await confirm({
                          title: "Stop the proxy?",
                          description: "Every site on this server goes offline until you start the proxy again. It does not restart on its own.",
                          confirmLabel: "Stop proxy",
                          danger: true,
                        })
                      )
                        stop.run();
                    }}
                    loading={stop.pending}
                  >
                    <Square /> Stop
                  </Button>
                )}
              </div>
            }
          />
          {switching ? (
            <div className="flex items-center gap-2.5 px-5 py-4 text-sm text-fg-2">
              <Loader2 className="size-4 flex-none animate-spin text-muted-foreground" />
              Follow the progress in the log above. Sites on this server are unreachable for a few seconds.
            </div>
          ) : (
            <>
              <dl className="grid grid-cols-1 divide-y divide-line sm:grid-cols-2 sm:divide-y-0">
                <div className="flex min-w-0 flex-col divide-y divide-line">
                  <Row label="Status">
                    <span className="flex items-center gap-2">
                      <Led color={status.running ? "var(--ok)" : "var(--bad)"} />
                      {status.running ? (
                        <>
                          Running
                          {status.startedAt && (
                            <span className="text-muted-foreground">
                              · <TimeAgo date={status.startedAt} />
                            </span>
                          )}
                        </>
                      ) : stopped ? (
                        "Stopped by an admin"
                      ) : status.exists ? (
                        "Stopped"
                      ) : (
                        "Not created"
                      )}
                    </span>
                  </Row>
                  <Row label="Container">
                    <code className="truncate font-mono text-xs">{status.container}</code>
                  </Row>
                  <Row label="Image">
                    <code className="truncate font-mono text-xs">{status.image}</code>
                  </Row>
                </div>
                <div className="flex min-w-0 flex-col divide-y divide-line sm:border-l sm:border-line">
                  <Row label="Ports">
                    <span className="tabular-nums">
                      {status.ports.http || status.ports.https ? `HTTP ${status.ports.http || "off"} · HTTPS ${status.ports.https || "off"}` : "None (tunnels only)"}
                    </span>
                  </Row>
                  <Row label="Sites">{files.filter((f) => f.kind === "service" || f.kind === "dashboard").length}</Row>
                  <Row label="Max upload">
                    <code className="font-mono text-xs">{kind === "nginx" ? settings.nginx.maxBodySize || maxBodySize : "Per service"}</code>
                  </Row>
                </div>
              </dl>
              <div className={cn("flex items-start gap-2.5 border-t border-line px-5 py-3 text-sm", test.state === "failed" ? "bg-bad-soft/50" : "text-fg-2")}>
                {test.state === "ok" ? (
                  <Check className="mt-0.5 size-4 flex-none text-ok" />
                ) : test.state === "failed" ? (
                  <TriangleAlert className="mt-0.5 size-4 flex-none text-bad" />
                ) : (
                  <Info className="mt-0.5 size-4 flex-none text-muted-foreground" />
                )}
                <div className="flex min-w-0 flex-1 flex-col gap-1">
                  <span className={test.state === "failed" ? "font-medium text-fg" : undefined}>
                    {test.state === "ok"
                      ? "Configuration test passed"
                      : test.state === "failed"
                        ? "Configuration test failed"
                        : `Configuration not tested: ${test.output.replace(/\.$/, "").toLowerCase()}`}
                  </span>
                  {test.state === "failed" && (
                    <Copyable value={test.output}>
                      <pre className="overflow-x-auto pr-8 font-mono text-xs leading-relaxed whitespace-pre-wrap text-muted-foreground">{test.output}</pre>
                    </Copyable>
                  )}
                </div>
                <Button size="xs" variant="ghost" onClick={() => rebuild.run()} loading={rebuild.pending} className="flex-none">
                  <Wrench /> Rebuild configs
                </Button>
              </div>
            </>
          )}
        </Card>
      )}

      {kind !== "none" && !switching && (
        <>
          {portsCard}
          <VisitorIpCard key={JSON.stringify(trustedProxies)} serverId={serverId} kind={kind} initial={trustedProxies} disabled={switching} />
          {kind === "nginx" && <NginxSettingsCard serverId={serverId} initial={settings.nginx} defaultBodySize={maxBodySize} />}
          {kind === "caddy" && <CaddySettingsCard serverId={serverId} initial={settings.caddy} acmeEmail={acmeEmail} />}
          {kind === "traefik" && <TraefikSettingsCard serverId={serverId} initial={settings.traefik} cloudflareAccounts={cloudflareAccounts} />}
          <DynamicConfigsCard serverId={serverId} kind={kind} managed={files} custom={customFiles} disabled={switching} running={status.running} />
          <BuiltInDefaultsCard key={JSON.stringify(defaults)} serverId={serverId} kind={kind} initial={defaults} disabled={switching} />
          {kind === "nginx" && customConfig !== null && <CustomConfigCard initial={customConfig} />}
          <ProxyContainerCard
            key={JSON.stringify(container)}
            serverId={serverId}
            kind={kind}
            initial={container}
            defaultImage={defaultImage}
            definition={definition}
            disabled={switching}
          />
          <ProxyHistoryCard serverId={serverId} changes={changes} disabled={switching} />
          <ProxyLogs serverId={serverId} />
        </>
      )}
    </>
  );
}

function Row({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-4 px-5 py-2.5 text-sm">
      <dt className="flex-none text-muted-foreground">{label}</dt>
      <dd className="flex min-w-0 justify-end text-right text-fg-2">{children}</dd>
    </div>
  );
}

function CustomConfigCard({ initial }: { initial: string }) {
  const [value, setValue] = React.useState(initial);
  const [saved, setSaved] = React.useState(initial);
  const [error, setError] = React.useState<string | null>(null);
  const dirty = value !== saved;
  const router = useRouter();
  const [pending, setPending] = React.useState(false);

  return (
    <Card>
      <form
        onSubmit={async (e) => {
          e.preventDefault();
          setError(null);
          setPending(true);
          const res = await saveProxyCustomConfig(value).finally(() => setPending(false));
          if (!res.ok) {
            // nginx errors are long: show them inline instead of a toast.
            setError(res.error);
            return;
          }
          setSaved(value);
          router.refresh();
        }}
      >
        <CardHeader
          title="Shared nginx directives"
          description={
            <>
              Extra directives for nginx&apos;s <code className="font-mono text-xs">http</code> block, like timeouts, headers or rate limit zones. They are tested with{" "}
              <code className="font-mono text-xs">nginx -t</code> before applying. They apply to every server that runs nginx.
            </>
          }
        />
        <CardBody className="flex flex-col gap-3 py-5">
          <CodeEditor
            value={value}
            onChange={setValue}
            language="text"
            minRows={8}
            maxHeight="28rem"
            placeholder={"# Example\nproxy_read_timeout 600s;\nlimit_req_zone $binary_remote_addr zone=api:10m rate=10r/s;"}
            aria-label="Shared nginx directives"
          />
          {error && (
            <Copyable value={error}>
              <div className="flex items-start gap-2.5 rounded-xl border border-bad/15 bg-bad-soft/60 py-3 pr-10 pl-3.5">
                <TriangleAlert className="mt-0.5 size-4 flex-none text-bad" />
                <pre className="min-w-0 flex-1 font-mono text-xs leading-relaxed break-words whitespace-pre-wrap text-fg-2">{error}</pre>
              </div>
            </Copyable>
          )}
        </CardBody>
        <CardFooter>
          <span className="truncate text-xs text-muted-foreground">{dirty ? "Unsaved changes" : saved.trim() ? "Applied" : "No custom directives"}</span>
          <div className="flex flex-none gap-2">
            {dirty && (
              <Button
                type="button"
                variant="ghost"
                size="sm"
                onClick={() => {
                  setValue(saved);
                  setError(null);
                }}
              >
                Discard
              </Button>
            )}
            <Button type="submit" size="sm" variant="primary" disabled={!dirty} loading={pending}>
              Test and apply
            </Button>
          </div>
        </CardFooter>
      </form>
    </Card>
  );
}

function ProxyLogs({ serverId }: { serverId: string }) {
  const [lines, setLines] = React.useState<LogLine[]>([]);
  const [loading, setLoading] = React.useState(false);
  const load = React.useCallback(async () => {
    setLoading(true);
    const res = await getProxyLogs(serverId);
    setLoading(false);
    setLines(res.ok ? res.data.map((l) => ({ text: l.text, time: "time" in l ? l.time : undefined })) : [{ text: res.error, error: true }]);
  }, [serverId]);

  React.useEffect(() => {
    let cancelled = false;
    void getProxyLogs(serverId).then((res) => {
      if (cancelled) return;
      setLines(res.ok ? res.data.map((l) => ({ text: l.text, time: "time" in l ? l.time : undefined })) : [{ text: res.error, error: true }]);
    });
    return () => {
      cancelled = true;
    };
  }, [serverId]);

  return (
    <div className="flex flex-col gap-3">
      <div className="flex items-center justify-between gap-3">
        <div className="flex flex-col">
          <h2 className="text-base font-medium text-fg">Logs</h2>
          <p className="text-sm text-muted-foreground">Proxy output, newest last.</p>
        </div>
        <Button size="sm" onClick={load} loading={loading}>
          <RotateCw /> Refresh
        </Button>
      </div>
      <LogViewer lines={lines} showTime height="min(50vh, 420px)" emptyText="No proxy output yet." filename="proxy.log" />
    </div>
  );
}
