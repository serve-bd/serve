import * as React from "react";
import Link from "@/components/link";
import { dnsProviders } from "@/lib/dns-providers";
import { ArrowUpRight, Cloud, Globe, Lock, LockOpen, MoreHorizontal, Pencil, Plus, RefreshCw, Star, Trash2, CornerDownRight, TriangleAlert, Users } from "lucide-react";
import { Button, buttonVariants } from "@/components/ui/button";
import { Badge, Card, CardHeader, EmptyState } from "@/components/ui/misc";
import { Menu, MenuContent, MenuItem, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import { Tooltip } from "@/components/ui/tooltip";
import { useConfirm } from "@/components/ui/confirm";
import { toast } from "@/components/ui/toast";
import { useAction } from "@/hooks/use-action";
import { generateDomain, removeDomain, reconnectDomainTunnel, retryCertificate, setPrimaryDomain, updateDomain } from "@/actions/services";
import { refreshTunnels } from "@/actions/integrations";
import { useCan } from "@/components/permissions";
import { cannotMessage } from "@/lib/permissions";
import { entryProblem } from "@/lib/entry-plan";
import { entryWays, MainServerDialog } from "@/screens/service/main-server";
import type { Props } from "./domain-fields";
import { type DomainRow, proxySubtitle, notServed, TunnelBadge, HttpsState, TunnelNotice, DnsBadge } from "./domain-state";
import { AddDomainDialog } from "./add-domain-dialog";
import { EditDomainDialog } from "./edit-domain-dialog";

export function DomainsManager(props: Props) {
  const can = useCan();
  const canManage = can("domains.manage");
  const [open, setOpen] = React.useState(false);
  const [choosingMain, setChoosingMain] = React.useState(false);
  const mainEntry = (props.entryServers?.length ?? 0) > 1 ? props.entryServers!.find((e) => e.main) : undefined;
  const [editing, setEditing] = React.useState<DomainRow | null>(null);
  const confirm = useConfirm();
  const generate = useAction(() => generateDomain(props.serviceId));
  const remove = useAction((id: string, dns: boolean) => removeDomain(id, dns), {
    onSuccess: (d) => {
      if (d?.warning) toast.warning("Domain removed", d.warning);
    },
  });
  const toggleHttps = useAction((id: string, https: boolean) => updateDomain(id, { https, forceHttps: https }));
  const retry = useAction(retryCertificate);
  const reconnect = useAction(reconnectDomainTunnel);
  const makePrimary = useAction(setPrimaryDomain, { result: "Primary domain set. Redeploy so SERVE_PUBLIC_URL uses it." });
  const used = new Set(props.domains.map((d) => d.tunnelId));
  const starting = props.tunnels.some((t) => used.has(t.id) && (t.status === "pending" || t.status === "down"));
  // While a tunnel these domains use is coming up, ask Cloudflare every few seconds instead of waiting for the worker's check.
  React.useEffect(() => {
    if (!starting) return;
    const started = Date.now();
    let busy = false;
    const timer = setInterval(async () => {
      if (Date.now() - started > 3 * 60_000) return clearInterval(timer);
      // One check at a time, even when Cloudflare answers slowly.
      if (busy) return;
      busy = true;
      // A status change reaches the page as a live event, which refreshes it.
      await refreshTunnels().catch(() => {});
      busy = false;
    }, 4000);
    return () => clearInterval(timer);
  }, [starting]);

  return (
    <Card className="overflow-hidden">
      <CardHeader
        title="Domains"
        description={proxySubtitle(props.proxyKind)}
        actions={
          <>
            {props.canGenerate && canManage && (
              <Button size="sm" onClick={() => generate.run()} loading={generate.pending}>
                <Globe /> Generate
              </Button>
            )}
            <Button size="sm" variant="primary" onClick={() => setOpen(true)} disabled={!canManage} title={canManage ? undefined : cannotMessage("domains.manage")}>
              <Plus /> Add domain
            </Button>
          </>
        }
      />
      {notServed(props) && props.domains.length > 0 && (
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5 border-b border-warn/25 bg-warn-soft px-4 py-2.5 text-sm text-fg-2 sm:px-5">
          <TriangleAlert className="size-4 flex-none text-warn" />
          <span className="min-w-0 flex-1">{notServed(props)}</span>
          {props.isAdmin && props.serverId && (
            <Link href={`/servers/${props.serverId}/proxy`} className={buttonVariants({ variant: "secondary", size: "sm" })}>
              Proxy settings
            </Link>
          )}
        </div>
      )}
      {props.balanceWarning && props.domains.length > 0 && (
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5 border-b border-warn/25 bg-warn-soft px-4 py-2.5 text-sm text-fg-2 sm:px-5">
          <TriangleAlert className="size-4 flex-none text-warn" />
          <span className="min-w-0 flex-1">{props.balanceWarning}</span>
          {props.isAdmin && (
            <Link href="/private-networks" className={buttonVariants({ variant: "secondary", size: "sm" })}>
              Private networks
            </Link>
          )}
        </div>
      )}
      {mainEntry && (
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1 border-b border-line bg-surface-2/60 px-4 py-2.5 text-sm sm:px-5">
          <span className="text-muted-foreground">Visitors enter through</span>
          <span className="font-medium text-fg">{mainEntry.name}</span>
          <span className="text-xs text-faint">{entryWays(mainEntry, props.entryDomains)}</span>
          {entryProblem(mainEntry) && (
            <Tooltip content={entryProblem(mainEntry)}>
              <Badge tone="bad">Can&apos;t take visitors</Badge>
            </Tooltip>
          )}
          <Button
            size="sm"
            variant="ghost"
            className="ml-auto"
            onClick={() => setChoosingMain(true)}
            disabled={!can("services.manage")}
            title={can("services.manage") ? undefined : cannotMessage("services.manage")}
          >
            Change
          </Button>
          <MainServerDialog serviceId={props.serviceId} servers={props.entryServers!} domains={props.entryDomains ?? []} open={choosingMain} onOpenChange={setChoosingMain} />
        </div>
      )}
      {props.domains.length === 0 ? (
        <EmptyState icon={<Globe />} title="No domains yet" description="Add your own domain or generate a free one to make this service reachable." />
      ) : (
        <div className="divide-y divide-line">
          {props.domains.map((d) => (
            <div key={d.id} className="flex items-start gap-3 px-4 py-4 sm:gap-4 sm:px-5">
              <div className="flex min-w-0 flex-1 flex-col gap-1">
                <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
                  <a
                    href={`${d.https || d.tunnel ? "https" : "http"}://${d.hostname}`}
                    target="_blank"
                    rel="noreferrer"
                    className="inline-flex min-w-0 max-w-full items-center gap-1 text-sm font-medium text-fg hover:text-primary"
                  >
                    <span className="truncate">{d.hostname}</span>
                    <ArrowUpRight className="size-3.5 shrink-0 text-faint" />
                  </a>
                  {notServed(props) && (
                    <Tooltip content={notServed(props)}>
                      <Badge tone="warn">Not served</Badge>
                    </Tooltip>
                  )}
                  {d.primary && (
                    <Badge tone="info">
                      <Star /> Primary
                    </Badge>
                  )}
                  {d.generated && <Badge>Generated</Badge>}
                  {props.wall && !d.redirectTo && (
                    <Badge>
                      <Users /> {props.wall}
                    </Badge>
                  )}
                  {d.tunnel || d.wantsTunnel ? (
                    <TunnelBadge d={d} tunnels={props.tunnels} />
                  ) : (
                    d.cloudflare && (
                      <Badge tone={(d.dnsProvider ?? "cloudflare") === "cloudflare" ? "warn" : "neutral"}>
                        {(d.dnsProvider ?? "cloudflare") === "cloudflare" ? <Cloud /> : <Globe />} {dnsProviders[d.dnsProvider ?? "cloudflare"].label}
                      </Badge>
                    )
                  )}
                </div>
                <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
                  {d.redirectTo ? (
                    <span className="inline-flex items-center gap-1">
                      <CornerDownRight className="size-3" /> Redirects to {d.redirectTo}
                    </span>
                  ) : (
                    <span className="font-mono">
                      → {d.composeService ? `${d.composeService}:` : "port "}
                      {d.port ?? props.defaultPort ?? 80}
                    </span>
                  )}
                  <HttpsState d={d} hasAcme={props.hasAcme} undeployed={props.undeployed} proxyKind={props.proxyKind} />
                </div>
                <TunnelNotice d={d} tunnels={props.tunnels} serverName={props.serverName} />
              </div>
              <div className="flex flex-none items-center gap-2 pt-0.5">
                <DnsBadge domainId={d.id} canFix={canManage && d.cloudflare && !d.tunnel} />
                <Menu>
                  <MenuTrigger
                    className="rounded-lg p-1.5 text-muted-foreground hover:bg-hover hover:text-fg disabled:opacity-40"
                    aria-label="Domain actions"
                    disabled={!canManage}
                    title={canManage ? undefined : cannotMessage("domains.manage")}
                  >
                    <MoreHorizontal className="size-4" />
                  </MenuTrigger>
                  <MenuContent>
                    {props.isAdmin && d.wantsTunnel && !d.tunnel && (
                      <>
                        <MenuItem onClick={() => reconnect.run(d.id)}>
                          <RefreshCw /> Reconnect to tunnel
                        </MenuItem>
                        <MenuSeparator />
                      </>
                    )}
                    {!d.redirectTo && (
                      <MenuItem onClick={() => setEditing(d)}>
                        <Pencil /> Edit
                      </MenuItem>
                    )}
                    {!d.primary && !d.redirectTo && (
                      <>
                        <MenuItem onClick={() => makePrimary.run(d.id)}>
                          <Star /> Make primary
                        </MenuItem>
                        <MenuSeparator />
                      </>
                    )}
                    {/* Tunnel domains get HTTPS from Cloudflare; there is nothing to toggle. */}
                    {!d.tunnel && !d.wantsTunnel && (
                      <>
                        <MenuItem onClick={() => toggleHttps.run(d.id, !d.https)}>
                          {d.https ? <LockOpen /> : <Lock />} {d.https ? "Use HTTP only" : "Enable HTTPS"}
                        </MenuItem>
                        {d.https && d.certificate?.status !== "active" && (
                          <MenuItem onClick={() => retry.run(d.id)}>
                            <RefreshCw /> Retry certificate
                          </MenuItem>
                        )}
                        <MenuSeparator />
                      </>
                    )}
                    <MenuItem
                      danger
                      onClick={async () => {
                        if (
                          await confirm({
                            title: `Remove ${d.hostname}?`,
                            description: d.managedRecord
                              ? `The DNS record Serve made in ${dnsProviders[d.dnsProvider ?? "cloudflare"].label} is deleted too.`
                              : "The domain stops routing to this service.",
                            confirmLabel: "Remove domain",
                            danger: true,
                          })
                        )
                          remove.run(d.id, true);
                      }}
                    >
                      <Trash2 /> Remove
                    </MenuItem>
                  </MenuContent>
                </Menu>
              </div>
            </div>
          ))}
        </div>
      )}
      <AddDomainDialog props={props} open={open} onOpenChange={setOpen} />
      {editing && <EditDomainDialog key={editing.id} props={props} domain={editing} onClose={() => setEditing(null)} />}
    </Card>
  );
}
