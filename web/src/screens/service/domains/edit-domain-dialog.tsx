import * as React from "react";
import useSWR from "swr";
import { Waypoints } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogBody, DialogClose, DialogContent, DialogFooter, DialogHeader } from "@/components/ui/dialog";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { toast } from "@/components/ui/toast";
import { useAction, showError } from "@/hooks/use-action";
import { domainRecordState, replaceDomain, setDomainRoute, updateDomain } from "@/actions/services";
import { findCloudflareZone } from "@/actions/integrations";
import { checkDomainOwnership } from "@/actions/verified-domains";
import { DomainProof } from "@/components/domain-proof";
import { cn } from "@/lib/utils";
import { useDebounced } from "@/hooks/use-client";
import { type Props, RouteCard, TlsChoice, ZoneBox } from "./domain-fields";
import { type DomainRow, NotServedNotice, notServed, challengeProblem, DnsRecordTable } from "./domain-state";

/**
 * Everything about a domain, as when adding it: its name, route or redirect, the compose service and
 * port, Cloudflare Tunnel or the server's IP, HTTPS and its certificate, and the DNS record in
 * Cloudflare. A new name is added and the old one removed (with the DNS record Serve made for it).
 */
export function EditDomainDialog({ props, domain, onClose }: { props: Props; domain: DomainRow; onClose: () => void }) {
  const compose = props.type === "compose";
  const [hostname, setHostname] = React.useState(domain.hostname);
  const renamed = hostname !== domain.hostname;
  const validHost = /^(\*\.)?([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/.test(hostname);
  const [mode, setMode] = React.useState<"route" | "redirect">(domain.redirectTo ? "redirect" : "route");
  const [redirect, setRedirect] = React.useState(domain.redirectTo ?? "");
  const [composeService, setComposeService] = React.useState(domain.composeService ?? props.composeServices[0] ?? "");
  const [port, setPort] = React.useState(domain.port ? String(domain.port) : "");
  const [tls, setTls] = React.useState<"auto" | "custom" | "none">(!domain.https && !domain.tunnel && !domain.wantsTunnel ? "none" : domain.certificateId ? "custom" : "auto");
  const [certificateId, setCertificateId] = React.useState(domain.certificateId ?? "");
  const [proof, setProof] = React.useState<{ recordName: string; recordValue: string } | null>(null);
  const [busy, setBusy] = React.useState(false);

  // The Cloudflare zone of the name as typed: it decides the tunnel and the DNS record options.
  const lookup = useDebounced(hostname, 500);
  const { data: zoneData, isLoading: zoneLoading } = useSWR(props.hasCloudflare && /\.[a-z]{2,}$/i.test(lookup) ? ["cf-zone", lookup] : null, async () => {
    const res = await findCloudflareZone(lookup);
    return res.ok ? res.data : null;
  });
  const zone = props.hasCloudflare && validHost && lookup === hostname ? (zoneData ?? null) : null;
  const known = !renamed ? props.tunnels.find((t) => t.id === domain.tunnelId) : undefined;
  const tunnel = props.isAdmin && props.proxyKind !== "none" ? (known ?? (zone ? props.tunnels.find((t) => t.accountId === zone.accountId) : undefined)) : undefined;
  const wasTunnel = domain.tunnel || domain.wantsTunnel;
  const [route, setRoute] = React.useState<"ip" | "tunnel">(wasTunnel ? "tunnel" : "ip");
  const viaTunnel = route === "tunnel" && (!!tunnel || (!renamed && domain.wantsTunnel));
  const routeChanged = viaTunnel !== wasTunnel;

  // The A record Serve keeps in Cloudflare, and whether Cloudflare proxies it.
  const { data: recordState } = useSWR(domain.managedRecord && !wasTunnel ? ["domain-record", domain.id] : null, async () => {
    const res = await domainRecordState(domain.id);
    return res.ok ? res.data : null;
  });
  const [record, setRecord] = React.useState<boolean | null>(null);
  const [proxied, setProxied] = React.useState<boolean | null>(null);
  const keepRecord = record ?? (renamed || routeChanged ? true : domain.managedRecord);
  const isProxied = proxied ?? recordState?.proxied ?? true;
  const dnsChanged = record !== null || proxied !== null || routeChanged;

  const https = mode === "redirect" ? tls !== "none" : viaTunnel ? false : tls !== "none";
  const ready =
    validHost &&
    (mode === "redirect" ? !!redirect.trim() : !compose || (!!composeService && !!port)) &&
    !(renamed && domain.generated) &&
    !(viaTunnel && hostname.startsWith("*."));

  const reroute = useAction((to: string | null) => setDomainRoute(domain.id, to));
  const update = useAction((input: Parameters<typeof updateDomain>[1]) => updateDomain(domain.id, input));
  const replace = useAction((input: Parameters<typeof replaceDomain>[1]) => replaceDomain(domain.id, input));

  const submit = async () => {
    setBusy(true);
    try {
      const warnings: string[] = [];
      const tlsFields = {
        https,
        // Keep the redirect setting while HTTPS stays on; turning HTTPS on redirects plain HTTP to it.
        forceHttps: https && (domain.https ? domain.forceHttps : true),
        certificateId: https && tls === "custom" && certificateId ? certificateId : null,
      };
      const target = {
        port: port ? Number(port) : null,
        ...(compose ? { composeService: composeService || null } : {}),
        redirectTo: mode === "redirect" ? redirect.trim() : null,
      };
      if (renamed) {
        // Another name: proved first (as when adding), then added and the old one removed.
        const owned = await checkDomainOwnership(hostname);
        if (!owned.ok) return void showError(owned.error);
        if (!owned.data.verified) return void setProof({ recordName: owned.data.recordName, recordValue: owned.data.recordValue });
        const r = await replace.run({
          hostname,
          ...target,
          ...tlsFields,
          cloudflare: zone && !viaTunnel ? { accountId: zone.accountId, zoneId: zone.zoneId, proxied: isProxied, createRecord: keepRecord } : null,
          tunnelId: viaTunnel && tunnel ? tunnel.id : null,
        });
        if (r === undefined) return;
        if (r.warning) warnings.push(r.warning);
      } else {
        // Only admins see (and may change) the route: for others it stays as it is.
        if (props.isAdmin && routeChanged) {
          if (viaTunnel && !tunnel)
            return void showError("No tunnel can serve this domain", `Create a Cloudflare Tunnel on ${props.serverName} for the account that manages ${hostname}.`);
          const r = await reroute.run(viaTunnel ? tunnel!.id : null);
          if (r === undefined) return;
          if (r?.warning) warnings.push(r.warning);
        }
        const r = await update.run({
          ...target,
          ...(viaTunnel ? {} : tlsFields),
          ...(zone && !viaTunnel && props.isAdmin && dnsChanged ? { dns: { accountId: zone.accountId, zoneId: zone.zoneId, record: keepRecord, proxied: isProxied } } : {}),
        });
        if (r === undefined) return;
        if (r?.warning) warnings.push(r.warning);
      }
      if (warnings.length) toast.warning(renamed ? `${hostname} saved` : "Domain saved", warnings.join(" "));
      onClose();
    } finally {
      setBusy(false);
    }
  };

  const detected = compose ? (props.composePorts[composeService] ?? []) : [];
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (ready) void submit();
          }}
        >
          <DialogHeader title={`Edit ${domain.hostname}`} description="Change anything about this domain. Applies right away; no redeploy needed." />
          <DialogBody>
            {/* The name, with the port it routes to beside it (a redirect has none). */}
            <div className={cn("grid gap-3", mode === "route" && "grid-cols-[minmax(0,1fr)_6.5rem]")}>
              <Field
                label="Domain"
                description={
                  domain.generated
                    ? "A generated address keeps its name. Add your own domain for another one."
                    : renamed
                      ? `${hostname || "The new name"} is added and ${domain.hostname} removed, with the DNS record Serve made for it.`
                      : undefined
                }
              >
                <Input
                  value={hostname}
                  onChange={(e) => {
                    setHostname(e.target.value.trim().toLowerCase());
                    setProof(null);
                    setRecord(null);
                  }}
                  disabled={domain.generated}
                  required
                  className="font-mono text-sm"
                />
              </Field>
              {mode === "route" && (
                <Field label="Port" optional={!compose}>
                  <Input
                    value={port}
                    onChange={(e) => setPort(e.target.value.replace(/\D/g, ""))}
                    // Empty uses the service's own port.
                    placeholder={String((compose ? detected[0] : props.defaultPort) ?? 80)}
                    title={!compose && props.defaultPort ? `Empty uses the service port (${props.defaultPort}).` : undefined}
                    inputMode="numeric"
                    required={compose}
                    className="font-mono text-sm"
                  />
                </Field>
              )}
            </div>
            {proof && <DomainProof recordName={proof.recordName} recordValue={proof.recordValue} domain={hostname.replace(/^\*\./, "")} />}
            <div className="grid grid-cols-2 gap-1 rounded-xl bg-sunken p-1">
              {(["route", "redirect"] as const).map((m) => (
                <button
                  key={m}
                  type="button"
                  onClick={() => setMode(m)}
                  // The primary domain is where the service lives (SERVE_PUBLIC_URL): it cannot redirect away.
                  disabled={m === "redirect" && domain.primary}
                  title={m === "redirect" && domain.primary ? "Make another domain primary first." : undefined}
                  className={cn(
                    "h-8 rounded-lg text-sm font-medium transition-all disabled:cursor-not-allowed disabled:opacity-50",
                    mode === m ? "bg-surface text-fg" : "text-muted-foreground hover:text-fg",
                  )}
                >
                  {m === "route" ? "Route to this service" : "Redirect to a URL"}
                </button>
              ))}
            </div>
            {mode === "redirect" ? (
              <Field label="Redirect to" description="Visitors are sent to this URL with a permanent redirect.">
                <Input value={redirect} onChange={(e) => setRedirect(e.target.value)} placeholder="https://www.example.com" required />
              </Field>
            ) : (
              compose && (
                <Field label="Compose service" description={detected.length ? `Ports in the compose file: ${detected.join(", ")}` : undefined}>
                  <Select
                    value={composeService}
                    onValueChange={(v) => {
                      setComposeService(v);
                      const first = props.composePorts[v]?.[0];
                      if (first) setPort(String(first));
                    }}
                    options={props.composeServices.map((sv) => ({
                      value: sv,
                      label: sv,
                      description: props.composePorts[sv]?.length ? `Ports ${props.composePorts[sv].join(", ")}` : undefined,
                    }))}
                  />
                </Field>
              )
            )}
            {zoneLoading && !zoneData && renamed && <p className="text-xs text-muted-foreground">Looking for {hostname} in your DNS accounts…</p>}
            {(tunnel || (domain.wantsTunnel && !renamed)) && props.isAdmin && (
              <div className="grid grid-cols-1 gap-2" role="radiogroup" aria-label="Route">
                {(["tunnel", "ip"] as const).map((r) => (
                  <RouteCard
                    key={r}
                    kind={r}
                    selected={route === r}
                    onSelect={() => {
                      setRoute(r);
                      setRecord(null);
                    }}
                    tunnelAccount={tunnel?.accountName ?? "Cloudflare"}
                    shared={tunnel?.shared}
                    serverIp={props.serverIp}
                  />
                ))}
              </div>
            )}
            {viaTunnel ? (
              <div className="flex gap-2.5 rounded-xl border border-line bg-surface-2 p-4 text-sm leading-relaxed text-fg-2">
                <Waypoints className="mt-0.5 size-4 flex-none text-[#f38020]" />
                <p>
                  <span className="font-mono text-fg">{hostname}</span> points at the tunnel{tunnel ? ` in ${tunnel.accountName}` : ""}. Cloudflare serves it over HTTPS, so no
                  certificate or open port is needed.
                </p>
              </div>
            ) : props.proxyKind === "none" ? (
              <NotServedNotice text={`${notServed(props)} The domain is saved, and served once a proxy runs.`} />
            ) : (
              <>
                {notServed(props) && <NotServedNotice text={`${notServed(props)} The domain is saved, and served once it runs again.`} />}
                <TlsChoice props={props} hostname={hostname} value={tls} onChange={setTls} certificateId={certificateId} onCertificate={setCertificateId} />
                {tls === "auto" && validHost && challengeProblem(props, !!zone && (props.proxyKind ?? "nginx") === "nginx") && (
                  <p className="rounded-xl border border-warn/25 bg-warn-soft px-3.5 py-2.5 text-xs leading-relaxed text-fg-2">
                    {challengeProblem(props, !!zone && (props.proxyKind ?? "nginx") === "nginx")} Route the domain through a Cloudflare Tunnel or add it from a Cloudflare zone for
                    DNS validation.
                  </p>
                )}
              </>
            )}
            {zone && !viaTunnel && (
              <ZoneBox
                zone={zone}
                ip={props.serverIp}
                record={keepRecord}
                onRecord={setRecord}
                proxied={isProxied}
                onProxied={setProxied}
                readOnly={!props.isAdmin}
                note={
                  !props.isAdmin
                    ? "An organization admin can change its DNS record."
                    : !keepRecord && domain.managedRecord
                      ? "Unticked: the A record Serve made is removed."
                      : undefined
                }
              />
            )}
            {!zone && renamed && validHost && props.serverIp && !viaTunnel && <DnsRecordTable hostname={hostname} ip={props.serverIp} />}
          </DialogBody>
          <DialogFooter>
            <DialogClose render={<Button variant="ghost" size="sm" />}>Cancel</DialogClose>
            <Button type="submit" variant="primary" size="sm" disabled={!ready} loading={busy}>
              {proof ? "Check again" : "Save"}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
