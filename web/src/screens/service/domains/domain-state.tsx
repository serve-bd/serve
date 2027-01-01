import useSWR from "swr";
import type { DnsProvider } from "@/lib/dns-providers";
import { Lock, LockOpen, TriangleAlert, Waypoints } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Badge, CopyButton } from "@/components/ui/misc";
import { Led } from "@/components/ui/status";
import { Tooltip } from "@/components/ui/tooltip";
import { useConfirm } from "@/components/ui/confirm";
import { useAction } from "@/hooks/use-action";
import { checkDomainDns, pointDomainAtMain } from "@/actions/services";
import { relativeRecordName } from "@/lib/dns-name";
import { cn } from "@/lib/utils";
import type { Props } from "./domain-fields";

export type DomainRow = {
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

type TunnelInfo = Props["tunnels"][number];

/** Live state of the tunnel a domain uses (or waits for). */
export function TunnelBadge({ d, tunnels }: { d: DomainRow; tunnels: TunnelInfo[] }) {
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
export function TunnelNotice({ d, tunnels, serverName }: { d: DomainRow; tunnels: TunnelInfo[]; serverName: string }) {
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

export function HttpsState({ d, hasAcme, undeployed, proxyKind = "nginx" }: { d: DomainRow; hasAcme: boolean; undeployed?: boolean; proxyKind?: string }) {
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
export function DnsBadge({ domainId, canFix }: { domainId: string; canFix?: boolean }) {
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
export function notServed(props: Pick<Props, "proxyKind" | "proxyState" | "serverName">) {
  const state = props.proxyKind === "none" ? "none" : props.proxyState;
  if (state === "none")
    return `No proxy runs on ${props.serverName}, so domains here are not served. Turn on a proxy in the server's Proxy settings, or reach the app through published ports.`;
  if (state === "stopped") return `The proxy on ${props.serverName} is stopped, so domains here are not served. Start it in the server's Proxy settings.`;
  if (state === "down") return `The proxy on ${props.serverName} is not running, so domains here are not served right now. Check the server's Proxy settings.`;
  return null;
}

export function proxySubtitle(kind = "nginx") {
  if (kind === "none") return "No proxy on this server — use published ports or your own proxy.";
  if (kind === "caddy") return "Traffic reaches your service through Caddy, which handles HTTPS automatically.";
  if (kind === "traefik") return "Traffic reaches your service through Traefik.";
  return "Traffic reaches your service through the built-in nginx proxy.";
}

export function httpsDescription(props: Props) {
  if (props.proxyKind === "caddy") return "Caddy obtains and renews the certificate automatically and redirects HTTP to HTTPS.";
  if (props.proxyKind === "traefik") {
    return props.hasAcme
      ? `Traefik's ACME resolver (${CHALLENGE[props.acmeChallenge ?? "http"]}) issues the certificate and HTTP redirects to HTTPS.`
      : "Add a Let's Encrypt email in Server settings so Traefik can request certificates.";
  }
  return props.hasAcme ? "Get a free certificate and redirect HTTP to HTTPS." : "Add a Let's Encrypt email in Server settings to enable automatic certificates.";
}

/** Whether a certificate's names cover a hostname (exact, or one wildcard level). */
export function certCovers(names: string[], host: string) {
  return names.some((n) => n === host || (n.startsWith("*.") && host.endsWith(n.slice(1)) && !host.slice(0, -n.length + 1).includes(".")));
}

/** Why Let's Encrypt cannot validate the domain over the network, or null when it can. */
export function challengeProblem(props: Props, viaDns: boolean) {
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
export function DnsRecordTable({ hostname, ip }: { hostname: string; ip: string }) {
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

export function NotServedNotice({ text }: { text: string }) {
  return (
    <div className="flex gap-2.5 rounded-xl border border-warn/25 bg-warn-soft p-3.5 text-xs leading-relaxed text-fg-2">
      <TriangleAlert className="mt-0.5 size-4 flex-none text-warn" />
      <p>{text}</p>
    </div>
  );
}
