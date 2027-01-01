/**
 * Which reverse proxy a server runs, and its global settings. Settings for
 * every kind are kept, so switching back restores the previous setup.
 */
export type ProxyKind = "nginx" | "caddy" | "traefik" | "none";
/** Kinds that run a proxy container. */
export type RunningKind = Exclude<ProxyKind, "none">;

/** A configuration file an admin added (stored in the database, written to disk on every sync). */
export type ProxyFile = { name: string; content: string };

/** Built-ins that can be switched off so custom files take over. All default to on. */
export type ProxyDefaults = {
  /** Serve's 404 page for unknown hosts. */
  catchAll?: boolean;
  /** With the catch-all on: a 302 redirect to this URL for unknown hosts instead of the 404 page. */
  unknownRedirect?: string | null;
  /** Serve's 503 page for stopped or unreachable services. */
  unavailablePage?: boolean;
  /** Caddy's automatic HTTP→HTTPS redirects / a Traefik entry point redirect for every request. */
  httpsRedirect?: boolean;
};

/** Changes to the proxy container itself. Environment values are stored encrypted. */
type ProxyContainerOverrides = {
  image?: string | null;
  args?: string[];
  env?: { name: string; value: string }[];
  volumes?: string[];
  ports?: string[];
};

type Common = { files?: ProxyFile[]; defaults?: ProxyDefaults; container?: ProxyContainerOverrides };

export type NginxSettings = {
  workerConnections?: number | null;
  /** This server's request body limit, like "100m" (DEFAULT_MAX_BODY_SIZE when unset). */
  maxBodySize?: string | null;
  keepaliveTimeout?: number | null;
  proxyConnectTimeout?: number | null;
  proxyReadTimeout?: number | null;
  gzipLevel?: number | null;
  serverTokens?: boolean;
} & Common;

export type CaddySettings = {
  /** ACME account email; falls back to the Let's Encrypt email in Settings. */
  email?: string | null;
  logLevel?: "DEBUG" | "INFO" | "WARN" | "ERROR";
  http3?: boolean;
  readTimeout?: number | null;
  writeTimeout?: number | null;
  idleTimeout?: number | null;
  /** Extra lines inside the global options block. */
  rawGlobal?: string | null;
} & Common;

export type TraefikSettings = {
  logLevel?: "DEBUG" | "INFO" | "WARN" | "ERROR";
  accessLog?: boolean;
  metrics?: boolean;
  dashboard?: { enabled: boolean; hostname: string; username: string; passwordHash: string } | null;
  acmeChallenge?: "http" | "tls" | "dns-cloudflare";
  cloudflareAccountId?: string | null;
} & Common;

export type ProxySwitchState = {
  state: "running" | "success" | "failed";
  from: ProxyKind;
  to: ProxyKind;
  startedAt: string;
  finishedAt?: string | null;
  error?: string | null;
  log: string;
};

export const proxyLabels: Record<ProxyKind, string> = { nginx: "nginx", caddy: "Caddy", traefik: "Traefik", none: "No proxy" };
