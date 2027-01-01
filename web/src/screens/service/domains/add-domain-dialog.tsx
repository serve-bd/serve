import * as React from "react";
import useSWR from "swr";
import { Lock, TriangleAlert } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogBody, DialogClose, DialogContent, DialogFooter, DialogHeader } from "@/components/ui/dialog";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { toast } from "@/components/ui/toast";
import { useAction, showError } from "@/hooks/use-action";
import { addDomain } from "@/actions/services";
import { findCloudflareZone } from "@/actions/integrations";
import { checkDomainOwnership } from "@/actions/verified-domains";
import { DomainProof } from "@/components/domain-proof";
import { cn } from "@/lib/utils";
import { useDebounced } from "@/hooks/use-client";
import { setMainServer } from "@/actions/main-server";
import { entryPlan, entryProblem } from "@/lib/entry-plan";
import { ApartNotice, EntryPlanNotice, EntryServerOption, reportMainServer } from "@/screens/service/main-server";
import { type Props, withEntry, RouteCard, TlsChoice, ZoneBox } from "./domain-fields";
import { NotServedNotice, notServed, challengeProblem, DnsRecordTable } from "./domain-state";

export function AddDomainDialog({ props, open, onOpenChange }: { props: Props; open: boolean; onOpenChange: (o: boolean) => void }) {
  // Apps on several servers: visitors enter through one of them, picked here. The options below
  // (tunnels, IP, certificates) are those of the picked server.
  const entries = props.entryServers ?? [];
  const mainEntry = entries.find((e) => e.main);
  const [entryId, setEntryId] = React.useState(mainEntry?.id ?? "");
  const entry = entries.length > 1 ? entries.find((e) => e.id === entryId) : undefined;
  const switching = !!entry && !entry.main;
  const p: Props = entry && switching ? withEntry(props, entry) : props;
  const entryBlocked = !!entry && (switching ? !!entryProblem(entry) || entryPlan(entry, props.entryDomains ?? []).blockers.length > 0 : false);
  const [hostname, setHostname] = React.useState("");
  // auto: the proxy gets a free certificate; custom: a stored certificate; none: plain HTTP, TLS ends in front of Serve.
  const [tls, setTls] = React.useState<"auto" | "custom" | "none">("auto");
  const [certificateId, setCertificateId] = React.useState<string>("");
  const https = tls !== "none";
  const [port, setPort] = React.useState(() => (p.type === "compose" ? String(p.composePorts[p.composeServices[0] ?? ""]?.[0] ?? "") : ""));
  const [composeService, setComposeService] = React.useState(p.composeServices[0] ?? "");
  const defaultPortFor = (svc: string) => String(p.composePorts[svc]?.[0] ?? "");
  const [createRecord, setCreateRecord] = React.useState(true);
  const [proxied, setProxied] = React.useState(true);
  const [redirect, setRedirect] = React.useState("");
  const [mode, setMode] = React.useState<"route" | "redirect">("route");
  const [showServers, setShowServers] = React.useState(false);

  const [step, setStep] = React.useState<1 | 2>(1);
  // The TXT record to add when the organization has not proved it owns the domain yet.
  const [proof, setProof] = React.useState<{ recordName: string; recordValue: string } | null>(null);
  const [checking, setChecking] = React.useState(false);
  const verifyThenContinue = async () => {
    setChecking(true);
    const res = await checkDomainOwnership(hostname).finally(() => setChecking(false));
    if (!res.ok) return void showError(res.error);
    if (res.data.verified) {
      setProof(null);
      setStep(2);
    } else setProof({ recordName: res.data.recordName, recordValue: res.data.recordValue });
  };
  const lookup = useDebounced(hostname, 500);
  const { data: zoneData, isLoading: zoneLoading } = useSWR(p.hasCloudflare && /\.[a-z]{2,}$/i.test(lookup) ? ["cf-zone", lookup] : null, async () => {
    const res = await findCloudflareZone(lookup);
    return res.ok ? res.data : null;
  });
  const zone = p.hasCloudflare && /\.[a-z]{2,}$/i.test(hostname) ? (zoneData ?? null) : null;
  // A tunnel ends at the proxy: with none on the server, it would lead nowhere.
  const tunnel = p.isAdmin && zone && p.proxyKind !== "none" ? p.tunnels.find((t) => t.accountId === zone.accountId) : undefined;
  // A tunnel, when the domain's Cloudflare account has one, is the default: it needs no public IP or open port.
  const [chosenRoute, setRoute] = React.useState<"ip" | "tunnel" | null>(null);
  const route = chosenRoute ?? (tunnel ? "tunnel" : "ip");
  const viaTunnel = !!tunnel && route === "tunnel";
  const validHost = /^(\*\.)?([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/.test(hostname);
  const step1Done = validHost && (mode === "redirect" ? !!redirect.trim() : p.type !== "compose" || (!!composeService && !!port));
  const close = (o: boolean) => {
    onOpenChange(o);
    if (!o) {
      setStep(1);
      setRoute(null);
      setShowServers(false);
    }
  };

  const { run, pending } = useAction(
    async () => {
      // The other server first: the domain is then added there, with its tunnel or IP.
      if (switching) {
        const res = await setMainServer(p.serviceId, entry.id);
        if (!res.ok) return res;
        reportMainServer(res.data, entry.name);
      }
      return addDomain(p.serviceId, {
        hostname,
        https,
        forceHttps: https,
        certificateId: tls === "custom" && certificateId ? certificateId : null,
        port: port ? Number(port) : null,
        composeService: p.type === "compose" ? composeService : null,
        redirectTo: mode === "redirect" ? redirect : null,
        cloudflare: zone && !viaTunnel ? { accountId: zone.accountId, zoneId: zone.zoneId, proxied, createRecord } : null,
        tunnelId: viaTunnel ? tunnel!.id : null,
      });
    },
    {
      onSuccess: (d) => {
        if (d.warning) toast.warning("Domain added", d.warning);
        close(false);
        setHostname("");
      },
    },
  );

  const routeCard = (r: "tunnel" | "ip") => (
    <RouteCard key={r} kind={r} selected={route === r} onSelect={() => setRoute(r)} tunnelAccount={tunnel?.accountName} shared={tunnel?.shared} serverIp={p.serverIp} />
  );

  return (
    <Dialog open={open} onOpenChange={close}>
      <DialogContent>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (step === 1) {
              if (step1Done) void verifyThenContinue();
              return;
            }
            void run();
          }}
        >
          <DialogHeader
            title={step === 1 ? "Add domain" : hostname}
            description={
              step === 1
                ? p.proxyKind === "none"
                  ? "Point a domain at this service. This server runs no proxy, so the domain is saved but not served until one runs."
                  : p.proxyKind === "caddy"
                    ? "Point a domain at this service. Caddy obtains and renews the certificate automatically."
                    : p.proxyKind === "traefik"
                      ? "Point a domain at this service. Traefik issues and renews the certificate."
                      : "Point a domain at this service. HTTPS certificates are issued automatically."
                : mode === "redirect"
                  ? `Redirects to ${redirect}`
                  : "Choose how visitors reach this domain."
            }
          />
          <DialogBody>
            <p className="-mt-1 text-xs font-medium text-faint">
              Step {step} of 2 · {step === 1 ? "Domain" : "Connection"}
            </p>
            {step === 1 ? (
              <>
                <Field label="Domain">
                  <Input
                    value={hostname}
                    onChange={(e) => {
                      setHostname(e.target.value.trim().toLowerCase());
                      setProof(null);
                    }}
                    placeholder="app.example.com"
                    autoFocus
                    required
                    className="font-mono text-sm"
                  />
                </Field>
                <div className="grid grid-cols-2 gap-1 rounded-xl bg-sunken p-1">
                  {(["route", "redirect"] as const).map((m) => (
                    <button
                      key={m}
                      type="button"
                      onClick={() => setMode(m)}
                      className={`h-8 rounded-lg text-sm font-medium transition-all ${mode === m ? "bg-surface text-fg" : "text-muted-foreground hover:text-fg"}`}
                    >
                      {m === "route" ? "Route to this service" : "Redirect to a URL"}
                    </button>
                  ))}
                </div>
                {proof && <DomainProof recordName={proof.recordName} recordValue={proof.recordValue} domain={hostname.replace(/^\*\./, "")} />}
                {mode === "redirect" ? (
                  <Field label="Redirect to" description="Visitors are sent to this URL with a permanent redirect.">
                    <Input value={redirect} onChange={(e) => setRedirect(e.target.value)} placeholder="https://www.example.com" required />
                  </Field>
                ) : (
                  <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
                    {p.type === "compose" && (
                      <Field label="Compose service">
                        <Select
                          value={composeService}
                          onValueChange={(v) => {
                            setComposeService(v);
                            setPort(defaultPortFor(v));
                          }}
                          options={p.composeServices.map((s) => ({ value: s, label: s }))}
                        />
                      </Field>
                    )}
                    <Field label="Container port" optional={p.type !== "compose"} description={p.type === "app" && p.defaultPort ? `Defaults to ${p.defaultPort}` : undefined}>
                      <Input
                        value={port}
                        onChange={(e) => setPort(e.target.value.replace(/\D/g, ""))}
                        placeholder={String(p.defaultPort ?? 80)}
                        inputMode="numeric"
                        required={p.type === "compose"}
                      />
                    </Field>
                  </div>
                )}
              </>
            ) : (
              <>
                {entries.length > 1 && (
                  <div className="flex flex-col gap-2">
                    {/* Usually the main server: the other servers fold away until asked for. */}
                    <div className="flex items-center gap-3 rounded-xl border border-line bg-surface-2 px-3.5 py-2.5 text-sm">
                      <span className="min-w-0 flex-1 truncate text-fg-2">
                        Visitors enter through <span className="font-medium text-fg">{(entry ?? mainEntry)?.name}</span>
                        <span className="text-muted-foreground">{switching ? " · becomes the main server" : " · main server"}</span>
                      </span>
                      <button type="button" onClick={() => setShowServers((v) => !v)} className="flex-none text-sm font-medium text-primary hover:underline">
                        {showServers ? "Done" : "Change"}
                      </button>
                    </div>
                    <div className={cn("flex flex-col gap-2", !showServers && "hidden")} role="radiogroup" aria-label="Visitors enter through">
                      {entries.map((e) => (
                        <EntryServerOption
                          key={e.id}
                          server={e}
                          selected={e.id === entryId}
                          onSelect={() => {
                            setEntryId(e.id);
                            setRoute(null);
                            setCertificateId("");
                          }}
                        />
                      ))}
                    </div>
                    {entry && switching && mainEntry && <EntryPlanNotice server={entry} plan={entryPlan(entry, props.entryDomains ?? [])} />}
                    {entry && !switching && entryProblem(entry) && <EntryPlanNotice server={entry} plan={{ moves: [], blockers: [] }} />}
                    {entry && switching && !entryBlocked && <ApartNotice server={entry} servers={entries} />}
                  </div>
                )}
                {zoneLoading && !zoneData && <p className="text-xs text-muted-foreground">Looking for {hostname} in your DNS accounts…</p>}
                {tunnel && <div className="grid grid-cols-1 gap-2">{(["tunnel", "ip"] as const).map(routeCard)}</div>}
                {viaTunnel ? (
                  <p className="flex items-center gap-2 rounded-xl border border-ok/25 bg-ok-soft px-3.5 py-2.5 text-sm text-fg-2">
                    <Lock className="size-3.5 flex-none text-ok" />
                    HTTPS by Cloudflare. No certificate or open port needed.
                  </p>
                ) : p.proxyKind === "none" ? (
                  <NotServedNotice text={`${notServed(p)} The domain is saved, and served once a proxy runs.`} />
                ) : (
                  <>
                    {notServed(p) && <NotServedNotice text={`${notServed(p)} The domain is saved, and served once it runs again.`} />}
                    <TlsChoice props={p} hostname={hostname} value={tls} onChange={setTls} certificateId={certificateId} onCertificate={setCertificateId} />
                    {tls === "auto" && !!hostname && challengeProblem(p, !!zone && (p.proxyKind ?? "nginx") === "nginx") && (
                      <p className="flex gap-2 text-xs leading-relaxed text-warn">
                        <TriangleAlert className="mt-0.5 size-3.5 flex-none" />
                        <span>
                          {challengeProblem(p, !!zone && (p.proxyKind ?? "nginx") === "nginx")} Route the domain through a Cloudflare Tunnel
                          {p.proxyKind === "traefik"
                            ? " or use the DNS challenge (Server → Proxy)"
                            : p.proxyKind === "caddy"
                              ? ""
                              : " or add it from a connected DNS account for DNS validation"}
                          .
                        </span>
                      </p>
                    )}
                  </>
                )}
                {zone && !viaTunnel && (
                  <ZoneBox
                    zone={zone}
                    ip={p.serverIp}
                    record={createRecord}
                    onRecord={setCreateRecord}
                    proxied={proxied}
                    onProxied={setProxied}
                    note={https && (p.proxyKind ?? "nginx") === "nginx" ? "The certificate is checked through DNS, so port 80 can stay closed." : undefined}
                  />
                )}
                {!zone && hostname && p.isAdmin && p.tunnels.length > 0 && (
                  <p className="text-xs leading-relaxed text-muted-foreground">
                    Domains in {p.tunnels.map((t) => t.accountName).join(" or ")} can use the Cloudflare Tunnel of this server.
                  </p>
                )}
                {!zone && hostname && p.serverIp && !viaTunnel && <DnsRecordTable hostname={hostname} ip={p.serverIp} />}
              </>
            )}
          </DialogBody>
          <DialogFooter>
            {step === 1 ? (
              <>
                <DialogClose render={<Button variant="ghost" size="sm" />}>Cancel</DialogClose>
                <Button type="submit" variant="primary" size="sm" disabled={!step1Done} loading={checking}>
                  {proof ? "Check again" : "Continue"}
                </Button>
              </>
            ) : (
              <>
                <Button type="button" variant="ghost" size="sm" onClick={() => setStep(1)}>
                  Back
                </Button>
                <Button type="submit" variant="primary" size="sm" loading={pending} disabled={entryBlocked}>
                  {switching ? `Switch to ${entry.name} and add` : "Add domain"}
                </Button>
              </>
            )}
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
