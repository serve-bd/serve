"use client";

import { type DnsProvider, dnsProviders } from "@/lib/dns-providers";
import * as React from "react";
import Link from "next/link";
import { ArrowUpRight, Cloud, Globe, Lock, LockOpen, MoreHorizontal, Pencil, Plus, RefreshCw, Star, Trash2, CornerDownRight, TriangleAlert, Users, Waypoints } from "lucide-react";
import { Button, buttonVariants } from "@/components/ui/button";
import { Badge, Card, CardHeader, CopyButton, EmptyState } from "@/components/ui/misc";
import { Dialog, DialogBody, DialogClose, DialogContent, DialogFooter, DialogHeader } from "@/components/ui/dialog";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { Checkbox } from "@/components/ui/checkbox";
import { Led } from "@/components/ui/status";
import { Menu, MenuContent, MenuItem, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import { Tooltip } from "@/components/ui/tooltip";
import { useConfirm } from "@/components/ui/confirm";
import { toast } from "@/components/ui/toast";
import { useAction, showError } from "@/hooks/use-action";
import {
  addDomain,
  checkDomainDns,
  pointDomainAtMain,
  generateDomain,
  domainRecordState,
  removeDomain,
  reconnectDomainTunnel,
  replaceDomain,
  retryCertificate,
  setDomainRoute,
  setPrimaryDomain,
  updateDomain,
} from "@/server/actions/services";
import { findCloudflareZone, refreshTunnels } from "@/server/actions/integrations";
import { checkDomainOwnership } from "@/server/actions/verified-domains";
import { DomainProof } from "@/components/domain-proof";
import useSWR from "swr";
import { relativeRecordName } from "@/lib/dns-name";
import { cn } from "@/lib/utils";
import { useCan } from "@/components/permissions";
import { cannotMessage } from "@/lib/permissions";
import { useDebounced } from "@/hooks/use-client";
import { setMainServer } from "@/server/actions/main-server";
import { type EntryDomain, type EntryServer, entryPlan, entryProblem } from "@/server/services/entry-plan";
import { ApartNotice, EntryPlanNotice, EntryServerOption, entryWays, MainServerDialog, reportMainServer } from "../main-server";

type DomainRow = {
  id: string;
  hostname: string;
  port: number | null;
  composeService: string | null;
  https: boolean;
  forceHttps: boolean;
  redirectTo: string | null;
  generated: boolean;
  /** The service's main domain: SERVE_PUBLIC_URL and links use it. */
  primary: boolean;
  cloudflare: boolean;
  /** Where the domain's DNS is, when its account is connected. */
  dnsProvider: DnsProvider | null;
  managedRecord: boolean;
  /** Routed through a Cloudflare Tunnel; HTTPS is handled by Cloudflare. */
  tunnel: boolean;
  tunnelId: string | null;
  /** Meant for a tunnel; with no tunnelId it waits for one to run on the server. */
  wantsTunnel: boolean;
  /** Why the last reconnect to a tunnel failed. */
  tunnelError: string | null;
  /** Cloudflare account that manages the domain's DNS, when known. */
  cloudflareAccountId: string | null;
  /** The certificate picked for this domain; null lets the proxy match one by name. */
  certificateId: string | null;
  certificate: { id: string; status: string; provider: string; error: string | null; expiresAt: string | null } | null;
};

type Props = {
  serviceId: string;
  /** Reverse proxy of the service's server. */
  proxyKind?: string;
  /** Whether that proxy runs now: "stopped" by an admin, "down" (crashed or missing), or "none" (no proxy). */
  proxyState?: "running" | "stopped" | "down" | "none";
  /** The service's server, for the link to its proxy settings. */
  serverId?: string;
  /** Host ports of the server's proxy. */
  proxyPorts?: { http: number; https: number };
  /** How Traefik's ACME resolver validates domains. */
  acmeChallenge?: "http" | "tls" | "dns-cloudflare";
  type: string;
  defaultPort: number | null;
  composeServices: string[];
  composePorts: Record<string, number[]>;
  hasCloudflare: boolean;
  hasAcme: boolean;
  /** Not deployed yet: certificates are requested on the first deploy. */
  undeployed?: boolean;
  /** The login wall is on: who gets past it (wallLabel). */
  wall?: string | null;
  serverIp: string | null;
  canGenerate: boolean;
  /** Tunnels from this service's server (one per Cloudflare account). */
  /** `shared`: the app's own tunnel on all its servers (Closest server). */
  tunnels: { id: string; accountId: string; accountName: string; status: string; statusMessage: string | null; shared?: boolean }[];
  /** Routing a domain through a tunnel is for organization admins only. */
  isAdmin: boolean;
  /** Name of the service's server, for messages. */
  serverName: string;
  /** `here`: stored on this service's server, the only ones its proxy can serve. */
  certificates: { id: string; name: string; domains: string[]; status: string; provider: string; serverId: string; serverName: string; here: boolean }[];
  domains: DomainRow[];
  /** An app on several servers: each of them, main first, and its domains as a switch reads them. */
  /** Load balancing over servers that share no private network with the main one: all visitors stay there. */
  balanceWarning?: string | null;
  entryServers?: EntryServer[];
  entryDomains?: EntryDomain[];
};

/** The dialog's view of another server: its proxy, address, tunnels and certificates. */
function withEntry(props: Props, e: EntryServer): Props {
  return {
    ...props,
    proxyKind: e.proxyKind,
    proxyState: e.proxyKind === "none" ? "none" : e.proxyStopped ? "stopped" : "running",
    serverId: e.id,
    proxyPorts: e.proxyPorts,
    acmeChallenge: e.acmeChallenge,
    serverIp: e.publicIp,
    serverName: e.name,
    tunnels: e.tunnels.map((t) => ({ id: t.id, accountId: t.accountId, accountName: t.accountName ?? "Cloudflare", status: t.status ?? "pending", statusMessage: null })),
    certificates: props.certificates.map((c) => ({ ...c, here: c.serverId === e.id })),
  };
}

type TunnelInfo = Props["tunnels"][number];

/** Live state of the tunnel a domain uses (or waits for). */
function TunnelBadge({ d, tunnels }: { d: DomainRow; tunnels: TunnelInfo[] }) {
  const t = tunnels.find((x) => x.id === d.tunnelId);
  if (!d.tunnel || !t)
    return (
      <Badge tone="bad">
        <Waypoints /> Waiting for a tunnel
      </Badge>
    );
  const state =
    t.status === "healthy"
      ? { tone: "warn" as const, label: t.shared ? "Closest server" : "Tunnel" }
      : t.status === "degraded"
        ? { tone: "warn" as const, label: "Tunnel degraded" }
        : t.status === "pending"
          ? { tone: "warn" as const, label: "Tunnel starting" }
          : { tone: "bad" as const, label: "Tunnel down" };
  return (
    <Badge tone={state.tone} title={t.statusMessage ?? undefined}>
      <Waypoints /> {state.label}
    </Badge>
  );
}

/** Why a tunnel domain does not answer, and what brings it back. */
function TunnelNotice({ d, tunnels, serverName }: { d: DomainRow; tunnels: TunnelInfo[]; serverName: string }) {
  const t = tunnels.find((x) => x.id === d.tunnelId);
  let text: string | null = null;
  if (d.tunnel && t && (t.status === "down" || t.status === "error"))
    text = `The tunnel is ${t.status === "error" ? "failing" : "down"}${t.statusMessage ? `: ${t.statusMessage}` : ""}. The connector restarts automatically; check Integrations → Cloudflare.`;
  else if (d.wantsTunnel && !d.tunnel) {
    text = d.tunnelError
      ? `Reconnecting failed: ${d.tunnelError}. Fix it, then use Reconnect to tunnel.`
      : tunnels.length
        ? `No tunnel on ${serverName} belongs to the Cloudflare account that manages ${d.hostname}. Connect that account and create a tunnel; this domain reconnects automatically.`
        : `${serverName} has no Cloudflare Tunnel. Connect Cloudflare and create a tunnel for this server; this domain reconnects automatically.`;
  }
  if (!text) return null;
  return <p className="mt-1 max-w-2xl rounded-lg bg-bad-soft px-2.5 py-1.5 text-xs leading-relaxed text-fg-2">{text}</p>;
}

function HttpsState({ d, hasAcme, undeployed, proxyKind = "nginx" }: { d: DomainRow; hasAcme: boolean; undeployed?: boolean; proxyKind?: string }) {
  if (d.wantsTunnel && !d.tunnel)
    return (
      <span className="inline-flex items-center gap-1.5 text-xs text-bad">
        <LockOpen className="size-3.5" /> Offline until a tunnel runs
      </span>
    );
  if (d.tunnel)
    return (
      <span className="inline-flex items-center gap-1.5 text-xs text-ok">
        <Lock className="size-3.5" /> HTTPS by Cloudflare
      </span>
    );
  if (!d.https)
    return (
      <span className="inline-flex items-center gap-1.5 text-xs text-muted-foreground">
        <LockOpen className="size-3.5" /> HTTP only
      </span>
    );
  const c = d.certificate;
  if (proxyKind === "none")
    return (
      <span className="inline-flex items-center gap-1.5 text-xs text-muted-foreground">
        <LockOpen className="size-3.5" /> No proxy
      </span>
    );
  // Caddy and Traefik obtain certificates themselves.
  if (!c && proxyKind !== "nginx") {
    return (
      <span className="inline-flex items-center gap-1.5 text-xs text-ok">
        <Lock className="size-3.5" /> Certificate by {proxyKind === "caddy" ? "Caddy" : "Traefik"}
      </span>
    );
  }
  if (!c && undeployed && hasAcme) {
    return (
      <Tooltip content="Serve asks for the certificate when the service is deployed for the first time.">
        <span className="inline-flex items-center gap-1.5 text-xs text-muted-foreground">
          <Lock className="size-3.5" /> Certificate on first deploy
        </span>
      </Tooltip>
    );
  }
  if (!c) {
    return (
      <Tooltip content={hasAcme ? "A certificate will be requested" : "Add a Let's Encrypt email in Server settings"}>
        <span className="inline-flex items-center gap-1.5 text-xs text-warn">
          <Led color="var(--warn)" /> {hasAcme ? "Waiting for certificate" : "No certificate"}
        </span>
      </Tooltip>
    );
  }
  if (c.status === "active")
    return (
      <span className="inline-flex items-center gap-1.5 text-xs text-ok">
        <Lock className="size-3.5" /> Secured
      </span>
    );
  if (c.status === "failed" || c.status === "expired")
    return (
      <Tooltip content={c.error ?? "Certificate request failed"}>
        <span className="inline-flex items-center gap-1.5 text-xs text-bad">
          <Led color="var(--bad)" /> Certificate {c.status}
        </span>
      </Tooltip>
    );
  return (
    <span className="inline-flex items-center gap-1.5 text-xs text-info">
      <Led color="var(--info)" pulse /> Issuing certificate
    </span>
  );
}

/** What the DNS check found, and what to change when it is not right. */
function dnsHint(state: { status: string; records: string[]; server?: string; expected?: string | null; main?: string | null } | null | undefined) {
  if (!state?.records.length) return "Checks public DNS";
  const to = `Resolves to ${state.records.join(", ")}.`;
  const main = state.main ?? "the main server";
  if (state.status === "other")
    return `${to} Visitors reach ${state.server}, not ${main}. ${state.server} only serves its own replicas, so visitors are not spread over the other servers. Point the record at ${state.expected ?? main}, or make ${state.server} the main server.`;
  if (state.status === "wrong" && state.expected) return `${to} Point it at ${state.expected} (${main}).`;
  return to;
}

/** What public DNS says about a domain; when it points at another server of the app, a way to fix it in Cloudflare. */
function DnsBadge({ domainId, canFix }: { domainId: string; canFix?: boolean }) {
  const {
    data: state,
    isValidating: loading,
    mutate,
  } = useSWR(
    ["dns", domainId],
    async () => {
      const res = await checkDomainDns(domainId);
      return res.ok ? res.data : null;
    },
    { revalidateOnFocus: false },
  );
  const check = () => void mutate();
  const map: Record<string, { tone: "ok" | "info" | "bad" | "warn" | "neutral"; label: string }> = {
    ok: { tone: "ok", label: "DNS OK" },
    proxied: { tone: "info", label: "Cloudflare proxy" },
    wrong: { tone: "bad", label: "Points elsewhere" },
    other: { tone: "warn", label: `Points to ${state?.server ?? "another server"}` },
    missing: { tone: "warn", label: "No DNS record" },
    unknown: { tone: "neutral", label: "DNS unknown" },
  };
  const m = state ? map[state.status] : null;
  const confirm = useConfirm();
  const fix = useAction(() => pointDomainAtMain(domainId), { onSuccess: () => void mutate(), refresh: false });
  const main = state?.main ?? "the main server";
  return (
    <span className="inline-flex items-center gap-1.5">
      <Tooltip content={dnsHint(state)}>
        <button type="button" onClick={check} className="inline-flex">
          <Badge tone={m?.tone ?? "neutral"}>{loading && !m ? "Checking…" : m?.label}</Badge>
        </button>
      </Tooltip>
      {canFix && state?.status === "other" && (
        <Button
          size="sm"
          variant="secondary"
          loading={fix.pending}
          onClick={async () => {
            if (
              await confirm({
                title: `Point it at ${main}?`,
                description: `Serve changes the DNS record from ${state.server} to ${state.expected ?? main}. A Cloudflare proxy setting stays as it is. Visitors move over as soon as the DNS provider has the change.`,
                confirmLabel: `Point to ${main}`,
              })
            )
              fix.run();
          }}
        >
          Point to {main}
        </Button>
      )}
    </span>
  );
}

const CHALLENGE: Record<string, string> = { http: "HTTP challenge", tls: "TLS-ALPN challenge", "dns-cloudflare": "DNS record" };

/** Card subtitle for the server's proxy. */
/** Why the domains get no visitors now (no proxy, or one that is not running), or null. */
function notServed(props: Pick<Props, "proxyKind" | "proxyState" | "serverName">) {
  const state = props.proxyKind === "none" ? "none" : props.proxyState;
  if (state === "none")
    return `No proxy runs on ${props.serverName}, so domains here are not served. Turn on a proxy in the server's Proxy settings, or reach the app through published ports.`;
  if (state === "stopped") return `The proxy on ${props.serverName} is stopped, so domains here are not served. Start it in the server's Proxy settings.`;
  if (state === "down") return `The proxy on ${props.serverName} is not running, so domains here are not served right now. Check the server's Proxy settings.`;
  return null;
}

function proxySubtitle(kind = "nginx") {
  if (kind === "none") return "No proxy on this server — use published ports or your own proxy.";
  if (kind === "caddy") return "Traffic reaches your service through Caddy, which handles HTTPS automatically.";
  if (kind === "traefik") return "Traffic reaches your service through Traefik.";
  return "Traffic reaches your service through the built-in nginx proxy.";
}

function httpsDescription(props: Props) {
  if (props.proxyKind === "caddy") return "Caddy obtains and renews the certificate automatically and redirects HTTP to HTTPS.";
  if (props.proxyKind === "traefik") {
    return props.hasAcme
      ? `Traefik's ACME resolver (${CHALLENGE[props.acmeChallenge ?? "http"]}) issues the certificate and HTTP redirects to HTTPS.`
      : "Add a Let's Encrypt email in Server settings so Traefik can request certificates.";
  }
  return props.hasAcme ? "Get a free certificate and redirect HTTP to HTTPS." : "Add a Let's Encrypt email in Server settings to enable automatic certificates.";
}

/** Whether a certificate's names cover a hostname (exact, or one wildcard level). */
function certCovers(names: string[], host: string) {
  return names.some((n) => n === host || (n.startsWith("*.") && host.endsWith(n.slice(1)) && !host.slice(0, -n.length + 1).includes(".")));
}

/** How the domain is secured: a free certificate, a stored one, or plain HTTP behind the user's own TLS. */
function TlsChoice({
  props,
  hostname,
  value,
  onChange,
  certificateId,
  onCertificate,
}: {
  props: Props;
  hostname: string;
  value: "auto" | "custom" | "none";
  onChange: (v: "auto" | "custom" | "none") => void;
  certificateId: string;
  onCertificate: (id: string) => void;
}) {
  const matching = props.certificates.filter((c) => !c.provider.startsWith("letsencrypt") && c.status === "active" && certCovers(c.domains, hostname));
  // Any of the organization's servers: one stored elsewhere is copied to this server on save.
  // The same certificate on several servers is offered once, the copy here first.
  const own = [...matching]
    .sort((a, b) => Number(b.here) - Number(a.here))
    .filter((c, i, all) => all.findIndex((x) => x.name === c.name && x.domains.join() === c.domains.join()) === i);
  const options: { id: "auto" | "custom" | "none"; title: string; body: string }[] = [
    { id: "auto", title: "Free certificate", body: httpsDescription(props) },
    ...(own.length || value === "custom" ? [{ id: "custom" as const, title: "My certificate", body: "A certificate you uploaded in Certificates." }] : []),
    { id: "none", title: "HTTP only", body: "No certificate. For when your own proxy, load balancer or CDN in front handles HTTPS." },
  ];
  const current = options.find((o) => o.id === value) ?? options[0];
  return (
    <div className="flex flex-col gap-2">
      <span className="text-sm font-medium text-fg">HTTPS</span>
      <div role="radiogroup" aria-label="HTTPS" className="grid auto-cols-fr grid-flow-col gap-1 rounded-xl bg-sunken p-1">
        {options.map((o) => (
          <button
            key={o.id}
            type="button"
            role="radio"
            aria-checked={value === o.id}
            onClick={() => {
              onChange(o.id);
              if (o.id === "custom" && !certificateId && own[0]) onCertificate(own[0].id);
            }}
            className={cn("h-8 rounded-lg text-sm font-medium transition-all", value === o.id ? "bg-surface text-fg" : "text-muted-foreground hover:text-fg")}
          >
            {o.title}
          </button>
        ))}
      </div>
      <p className="text-xs leading-relaxed text-muted-foreground">{current.body}</p>
      {value === "custom" && own.length > 0 && (
        <Select
          value={certificateId}
          onValueChange={onCertificate}
          options={own.map((c) => ({
            value: c.id,
            label: c.name,
            description: `${c.domains.join(", ")}${c.here ? "" : ` · copied from ${c.serverName} to ${props.serverName} on save`}`,
          }))}
        />
      )}
      {value === "none" && (
        <p className="text-xs leading-relaxed text-muted-foreground">
          Point your proxy at this server&apos;s HTTP port and pass <span className="font-mono">X-Forwarded-Proto: https</span>; the app then sees the request as HTTPS.
        </p>
      )}
    </div>
  );
}

/** Why Let's Encrypt cannot validate the domain over the network, or null when it can. */
function challengeProblem(props: Props, viaDns: boolean) {
  const kind = props.proxyKind ?? "nginx";
  if (kind === "none" || viaDns) return null;
  const tls = kind === "traefik" && props.acmeChallenge === "tls";
  if (kind === "traefik" && props.acmeChallenge === "dns-cloudflare") return null;
  const port = tls ? 443 : 80;
  const actual = tls ? props.proxyPorts?.https : props.proxyPorts?.http;
  if (!props.serverIp) return "This server has no public IP, so Let's Encrypt cannot reach it to validate the domain.";
  if (actual === 0) return "The proxy takes no ports on this server, so Let's Encrypt cannot reach it. Use a Cloudflare Tunnel or connect the account that holds its DNS.";
  if (actual && actual !== port) return `The proxy listens on port ${actual} instead of ${port}, so Let's Encrypt cannot validate the domain.`;
  return null;
}

/** The record to add at the DNS provider, with copy buttons. */
function DnsRecordTable({ hostname, ip }: { hostname: string; ip: string }) {
  // Most providers want the name relative to the zone: "app" for app.example.com, "@" for the apex.
  const relative = relativeRecordName(hostname);
  const cell = "flex min-w-0 items-center gap-1.5 px-3 py-2.5";
  return (
    <div className="flex flex-col gap-2">
      <p className="text-sm font-medium text-fg">Add this record at your DNS provider</p>
      <div className="overflow-hidden rounded-xl border border-line text-sm">
        <div className="grid grid-cols-[4rem_minmax(0,1fr)_minmax(0,1.2fr)_4rem] bg-surface-2 text-xs font-medium text-muted-foreground">
          <span className="px-3 py-2">Type</span>
          <span className="px-3 py-2">Name</span>
          <span className="px-3 py-2">Value</span>
          <span className="px-3 py-2">TTL</span>
        </div>
        <div className="grid grid-cols-[4rem_minmax(0,1fr)_minmax(0,1.2fr)_4rem] border-t border-line font-mono text-xs">
          <span className={cell}>A</span>
          <span className={cell}>
            <span className="truncate" title={hostname}>
              {relative}
            </span>
            <CopyButton value={relative} />
          </span>
          <span className={cell}>
            <span className="truncate">{ip}</span>
            <CopyButton value={ip} />
          </span>
          <span className={cn(cell, "font-sans text-muted-foreground")}>Auto</span>
        </div>
      </div>
      <p className="text-xs leading-relaxed text-muted-foreground">
        Name is relative to your domain{relative !== "@" ? ` (${hostname})` : ""}; some providers want the full name instead. Changes can take a few minutes.
      </p>
    </div>
  );
}

function NotServedNotice({ text }: { text: string }) {
  return (
    <div className="flex gap-2.5 rounded-xl border border-warn/25 bg-warn-soft p-3.5 text-xs leading-relaxed text-fg-2">
      <TriangleAlert className="mt-0.5 size-4 flex-none text-warn" />
      <p>{text}</p>
    </div>
  );
}

/** One way to reach the domain: a Cloudflare Tunnel of the server, or the server's public IP. */
function RouteCard({
  kind,
  selected,
  onSelect,
  tunnelAccount,
  shared,
  serverIp,
}: {
  kind: "tunnel" | "ip";
  selected: boolean;
  onSelect: () => void;
  tunnelAccount?: string;
  /** The tunnel is the app's own, on all its servers (Closest server). */
  shared?: boolean;
  serverIp: string | null;
}) {
  return (
    <button
      type="button"
      role="radio"
      aria-checked={selected}
      onClick={onSelect}
      className={cn(
        "flex items-start gap-3 rounded-xl border p-3.5 text-left transition-colors",
        selected ? "border-primary bg-primary-soft/40 ring-1 ring-primary/30" : "border-line bg-surface hover:border-line-strong",
      )}
    >
      <span className={cn("mt-0.5 flex size-4 flex-none items-center justify-center rounded-full border", selected ? "border-primary" : "border-line-strong")}>
        {selected && <span className="size-2 rounded-full bg-primary" />}
      </span>
      <span className="flex min-w-0 flex-col gap-0.5">
        <span className="flex items-center gap-1.5 text-sm font-medium text-fg">
          {kind === "tunnel" ? <Waypoints className="size-3.5 text-[#f38020]" /> : <Globe className="size-3.5 text-muted-foreground" />}
          {kind === "tunnel" ? (shared ? "Closest server" : "Cloudflare Tunnel") : "Server IP"}
          {kind === "tunnel" && <Badge tone="info">{shared ? "On for this app" : "Recommended"}</Badge>}
        </span>
        <span className="text-xs leading-relaxed text-muted-foreground">
          {kind === "tunnel"
            ? shared
              ? `Through the app's shared tunnel in ${tunnelAccount}: each visitor reaches the nearest of its servers.`
              : `Through the tunnel in ${tunnelAccount}. HTTPS by Cloudflare; no public IP or open port needed.`
            : serverIp
              ? `Visitors connect to ${serverIp}. Ports 80 and 443 must be reachable.`
              : "Visitors connect to the server's public IP. Set it in the server settings first."}
        </span>
      </span>
    </button>
  );
}

function AddDomainDialog({ props, open, onOpenChange }: { props: Props; open: boolean; onOpenChange: (o: boolean) => void }) {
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

/**
 * Everything about a domain, as when adding it: its name, route or redirect, the compose service and
 * port, Cloudflare Tunnel or the server's IP, HTTPS and its certificate, and the DNS record in
 * Cloudflare. A new name is added and the old one removed (with the DNS record Serve made for it).
 */
function EditDomainDialog({ props, domain, onClose }: { props: Props; domain: DomainRow; onClose: () => void }) {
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

/** The A record Serve makes in the domain's zone at its DNS provider (at Cloudflare with its orange cloud): one compact box. */
function ZoneBox({
  zone,
  ip,
  record,
  onRecord,
  proxied,
  onProxied,
  readOnly,
  note,
}: {
  zone: { zoneName: string; accountName: string; provider: DnsProvider };
  ip: string | null | undefined;
  record: boolean;
  onRecord: (on: boolean) => void;
  proxied: boolean;
  onProxied: (on: boolean) => void;
  readOnly?: boolean;
  note?: string;
}) {
  const provider = dnsProviders[zone.provider].label;
  const canProxy = zone.provider === "cloudflare";
  return (
    <div className="flex flex-col gap-2 rounded-xl border border-line bg-surface-2 px-3.5 py-3 text-sm">
      <div className="flex min-w-0 items-center gap-2 text-fg-2" title={`${provider} account: ${zone.accountName}`}>
        {canProxy ? <Cloud className="size-4 flex-none text-[#f38020]" /> : <Globe className="size-4 flex-none text-muted-foreground" />}
        <span className="truncate">
          <span className="font-medium text-fg">{zone.zoneName}</span> is in {provider}
        </span>
      </div>
      <div className="flex flex-wrap items-center gap-x-5 gap-y-2">
        <label className="flex items-center gap-2">
          <Checkbox checked={record} disabled={readOnly || !ip} onCheckedChange={(c) => onRecord(!!c)} />
          {ip ? (
            <span>
              A record → <span className="font-mono text-xs">{ip}</span>
            </span>
          ) : (
            <span className="text-muted-foreground">A record (set the server IP first)</span>
          )}
        </label>
        {record && canProxy && (
          // Cloudflare's own "Proxy status" control.
          <div role="radiogroup" aria-label="Proxy status" className="flex items-center rounded-lg border border-line bg-surface p-0.5 text-xs font-medium">
            {(
              [
                [true, "Proxied", "Visitors reach Cloudflare, which forwards them to the server: hides its IP, adds CDN and DDoS protection."],
                [false, "DNS only", "Visitors connect straight to the server's IP."],
              ] as const
            ).map(([value, label, help]) => (
              <Tooltip key={label} content={help}>
                <button
                  type="button"
                  role="radio"
                  aria-checked={proxied === value}
                  disabled={readOnly}
                  onClick={() => onProxied(value)}
                  className={cn(
                    "flex items-center gap-1.5 rounded-md px-2.5 py-1 transition-colors disabled:opacity-60",
                    proxied === value ? "bg-surface-2 text-fg" : "text-muted-foreground hover:text-fg",
                  )}
                >
                  <Cloud className={cn("size-3.5", value ? "text-[#f38020]" : "text-faint")} />
                  {label}
                </button>
              </Tooltip>
            ))}
          </div>
        )}
      </div>
      {note && <p className="text-xs text-muted-foreground">{note}</p>}
    </div>
  );
}
