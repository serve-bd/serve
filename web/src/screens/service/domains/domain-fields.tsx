import { type DnsProvider, dnsProviders } from "@/lib/dns-providers";
import { Cloud, Globe, Waypoints } from "lucide-react";
import { Badge } from "@/components/ui/misc";
import { Select } from "@/components/ui/select";
import { Checkbox } from "@/components/ui/checkbox";
import { Tooltip } from "@/components/ui/tooltip";
import { cn } from "@/lib/utils";
import type { EntryDomain, EntryServer } from "@/lib/entry-plan";
import { type DomainRow, certCovers, httpsDescription } from "./domain-state";

export type Props = {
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
export function withEntry(props: Props, e: EntryServer): Props {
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

/** How the domain is secured: a free certificate, a stored one, or plain HTTP behind the user's own TLS. */
export function TlsChoice({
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

/** One way to reach the domain: a Cloudflare Tunnel of the server, or the server's public IP. */
export function RouteCard({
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

/** The A record Serve makes in the domain's zone at its DNS provider (at Cloudflare with its orange cloud): one compact box. */
export function ZoneBox({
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
