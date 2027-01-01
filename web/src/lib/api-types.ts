/** What the server (src/server/) answers with. */
import type { DayBar } from "@/lib/uptime";
import type { SeriesPoint } from "@/lib/metric-combine";
import type { AiKind, AiMessageView, AiModel, AiStatus } from "@/lib/ai";
import type { Dependency, StackKind } from "@/lib/stack";
import type { BindAddress, DbEngine, RestartPolicy } from "@/lib/service-types";
import type { Finding } from "@/lib/image-scan";
import type { DiffLine } from "@/lib/line-diff";
import type { IncidentImpact, IncidentState, NoticeKind, StatusDesign, StatusLevel, StatusTemplate, StatusVisibility, SubscribeConfig } from "@/lib/status-page";
import type { ProxyDefaults, ProxyFile, ProxyKind, ProxySwitchState } from "@/lib/proxy-config";
import type { TrustedProxies } from "@/lib/trusted-proxies";
import type { DnsProvider } from "@/lib/dns-providers";

export type DeployBucket = {
  t: number;
  n: number;
  failed: number;
};

/** "waiting": held for approval (deploy rules), not queued yet. */
type DeploymentStatus = "building" | "deploying" | "failed" | "success" | "cancelled" | "waiting" | "queued" | "superseded";

export type IncidentRow = {
  id: string;
  kind: "down" | "crashloop" | "resource";
  severity: "warning" | "critical";
  title: string;
  detail: string | null;
  startedAt: string;
  resolvedAt: string | null;
  serviceId: string | null;
  serviceName: string | null;
  projectId: string | null;
  serverId: string | null;
  serverName: string | null;
};

type MonitorKind = "http" | "container";

type MonitorStatus = "pending" | "down" | "up" | "paused";

type BackupState = "none" | "running" | "failed" | "ok";

export type CertificateStatus = "pending" | "failed" | "issuing" | "active" | "expired";

export type WidgetData = {
  progress:
    | {
        id: string;
        serviceId: string;
        status: DeploymentStatus;
        createdAt: Date;
        serviceName: string;
        projectId: string;
        projectName: string;
      }[]
    | undefined;
  builds:
    | {
        serviceId: string;
        ms: number;
        n: number;
        serviceName: string;
        projectId: string;
        projectName: string;
      }[]
    | undefined;
  incidents: IncidentRow[] | undefined;
  uptime:
    | {
        serviceId: string;
        serviceName: string;
        projectId: string;
        projectName: string;
        environmentName: string;
        kind: MonitorKind;
        status: MonitorStatus;
        enabled: boolean;
        lastLatencyMs: number | null;
        lastCheckedAt: string | null;
        lastError: string | null;
        bars: DayBar[];
      }[]
    | undefined;
  backups:
    | {
        state: BackupState;
        at: Date | null;
        next: Date | null;
        serviceId: string;
        target: string | null;
        serviceName: string;
        projectId: string;
        projectName: string;
      }[]
    | null
    | undefined;
  certificates:
    | {
        id: string;
        name: string;
        status: CertificateStatus;
        expiresAt: Date | null;
        autoRenew: boolean;
      }[]
    | undefined;
  security:
    | {
        on: boolean;
        rows: {
          serviceId: string;
          critical: number;
          high: number;
          serviceName: string;
          projectId: string;
          projectName: string;
        }[];
      }
    | undefined;
  updates:
    | {
        serviceId: string;
        build: boolean;
        version: string | null;
        serviceName: string;
        projectId: string;
        projectName: string;
      }[]
    | undefined;
  busiest:
    | {
        serviceId: string;
        cpu: number;
        memory: number;
        memoryLimit: number | null;
        at: string;
        serviceName: string;
        projectId: string;
        projectName: string;
      }[]
    | undefined;
  storage:
    | {
        serviceId: string;
        key: string;
        label: string;
        bytes: number;
        serviceName: string;
        projectId: string;
        projectName: string;
      }[]
    | undefined;
  sites:
    | {
        serviceId: string;
        address: string;
        url: string;
        serviceName: string;
        projectId: string;
        projectName: string;
      }[]
    | undefined;
  tasks:
    | {
        next: Date | null;
        id: string;
        serviceId: string;
        name: string;
        lastStatus: string | null;
        lastRunAt: Date | null;
        serviceName: string;
        projectId: string;
        projectName: string;
      }[]
    | undefined;
  feed:
    | {
        id: string;
        action: string;
        message: string;
        createdAt: Date;
        projectId: string | null;
        targetId: string | null;
        targetType: string | null;
        userName: string | null;
      }[]
    | undefined;
  ai:
    | {
        mine: {
          tokens: number;
          cost: number;
        };
        all: {
          tokens: number;
          cost: number;
        } | null;
        limit: number | null;
      }
    | null
    | undefined;
  traffic: Record<
    string,
    {
      hours: number;
      hasDomains: boolean;
      projectName: string | null;
      points: {
        t: number;
        v: number;
      }[];
      requests: number;
      errors: number;
      avgMs: number | null;
    } | null
  >;
  service: Record<
    string,
    {
      series: never[] | SeriesPoint[];
      serviceId: string;
      serviceName: string;
      projectId: string;
      projectName: string;
    } | null
  >;
};

export declare const aiSettingsProps: () => Promise<{
  providers: {
    hasKey: boolean;
    id: string;
    kind: AiKind;
    name: string;
    /** Only for an own (OpenAI-compatible) address. */
    baseUrl: string | null;
    /** A Root admin saved an address inside the private network: only then may requests go there. */
    allowPrivate: boolean;
    enabled: boolean;
    models: AiModel[];
    createdAt: Date;
    updatedAt: Date;
  }[];
  settings: {
    providerId: string | null;
    model: string | null;
    monthlyLimit: number | null;
  };
  people: {
    userId: string | null;
    name: string | null;
    tokens: number;
    cost: number;
    unpriced: number;
  }[];
  isInstanceAdmin: boolean;
}>;

type ConnectorUpdate = {
  /** Newer image published for the connector's tag. */
  available: boolean;
  /** Pulled already, but the running container still uses the old image. */
  pulled: boolean;
  latestVersion: string | null;
  error: string | null;
};

export type TunnelDetails = {
  cloudflare:
    | {
        ok: true;
        status: string;
        createdAt: string | null;
        activeAt: string | null;
        inactiveAt: string | null;
        connections: {
          id: string;
          colo: string;
          originIp: string | null;
          openedAt: string | null;
          version: string | null;
          pending: boolean;
        }[];
      }
    | {
        ok: false;
        error: string;
      };
  connector:
    | {
        ok: true;
        exists: false;
      }
    | {
        ok: true;
        exists: true;
        state: string;
        running: boolean;
        startedAt: string | null;
        image: string;
        restarts: number;
        error: string | null;
        imageId: string;
        update: ConnectorUpdate | null;
      }
    | {
        ok: false;
        error: string;
      };
};

export type GitProviderType = "gitlab" | "gitea" | "bitbucket" | "github-app" | "github" | "bitbucket-dc" | "ssh";

export type RegistryKind = "gitlab" | "dockerhub" | "ghcr" | "generic";

export declare const orgMonitors: () => Promise<
  {
    serviceId: string;
    serviceName: string;
    projectId: string;
    projectName: string;
    environmentName: string;
    kind: MonitorKind;
    status: MonitorStatus;
    enabled: boolean;
    lastLatencyMs: number | null;
    lastCheckedAt: string | null;
    lastError: string | null;
    bars: DayBar[];
  }[]
>;

export type MeshNetworkView = {
  id: string;
  name: string;
  /** This server is in it. */
  member: boolean;
  servers: {
    id: string;
    name: string;
    joined: boolean;
  }[];
};

export type CloneSummary = {
  environmentId: string;
  services: {
    id: string;
    name: string;
    type: string;
    from: string;
  }[];
  variables: number;
  sharedVariables: number;
  domains: number;
  /** Things the copy left out, for the summary. */
  notes: string[];
  copyingData: boolean;
};

type KeptKind = "database" | "volume";

/** Data a deleted service left on its server, as the canvas and the API show it (never the database's password). */
export type KeptData = {
  kind: KeptKind;
  id: string;
  /** Docker volume name, or an absolute host path (databases on a folder). */
  volume: string;
  /** The deleted service's name and kind. */
  serviceName: string;
  serviceType: "database" | "app" | "compose";
  engine: "postgres" | "mysql" | "mariadb" | "mongodb" | "redis" | "valkey" | "clickhouse" | "influxdb" | null;
  version: string | null;
  mountPath: string | null;
  /** Made by Serve: deleting the data deletes the volume. */
  owned: boolean;
  /** Last measured size; null when not known. */
  bytes: number | null;
  serverId: string;
  serverName: string;
  createdAt: Date;
};

type PlanService = {
  key: string;
  kind: StackKind;
  action: "create" | "update" | "unchanged";
  serviceId: string | null;
  /** The service's name in Serve (a new one may get a suffix when the name is taken). */
  name: string;
  /** What changes, readable: "image: nginx:1 → nginx:2", "variables: +API_KEY". */
  changes: string[];
  /** Values changed in the dashboard since the last up, kept (without --force). */
  kept: string[];
  wave: number;
  needs: Dependency[];
  /** The folder the CLI uploads, relative to the file. */
  upload: string | null;
  /** The git login it uses. */
  gitLogin: string | null;
};

export type StackPlan = {
  stack: string | null;
  /** True when the file can be applied: nothing missing, no errors. */
  ready: boolean;
  needs: {
    variables: string[];
    files: string[];
  };
  errors: string[];
  warnings: string[];
  services: PlanService[];
  /** Services of the stack that left the file. */
  orphans: {
    key: string;
    serviceId: string;
    name: string;
    remove: boolean;
  }[];
  waves: string[][];
};

/** Tab of the service page that fixes the problem. */
type IssueTab = "security" | "domains" | "deployments" | "overview";

/** `onPage`: the service's page shows it already (the image updates strip): the banner leaves it out. */
export type ServiceIssue = {
  tone: "bad" | "warn";
  text: string;
  tab: IssueTab;
  onPage?: boolean;
};

/** One of an app's other servers, as its copy card on the canvas shows it. */
export type CardCopy = {
  serverId: string;
  serverName: string;
  /**
   * Load balancing: "traffic", or why it gets none (network, address, deploy, down), or "standby"
   * (main server first). Otherwise how its deploy went: running, failed, pending.
   */
  state: "traffic" | "pending" | "running" | "failed" | "down" | "standby" | "network" | "address" | "deploy";
  /** Load balancing: its share of the visitors, in percent. */
  share: number | null;
};

/**
 * How an app reaches its other servers: the main server spreads visitors over them (balance),
 * Cloudflare sends each visitor to the nearest (closest), or they only run it (copies).
 */
type CardSpread = {
  mode: "balance" | "copies" | "closest";
  tunnelStatus: string | null;
  /** Load balancing: the main server's own share of the visitors, in percent. */
  mainShare: number | null;
  copies: CardCopy[];
};

type ServiceUse = {
  id: string;
  variables: string[];
  /** Uses a private name (host, port, connection URL) rather than a public one. */
  private: boolean;
  /** Private names this service cannot reach from every server it runs on: they do not resolve. */
  broken: boolean;
};

/** label: the short name the card shows (service name and the volume's own name); name: Docker's, or the folder. */
type CardVolume = {
  name: string;
  label: string;
  mountPath: string | null;
  bytes: number | null;
  bind: boolean;
};

export type ServiceCardData = {
  id: string;
  name: string;
  type: string;
  icon: string | null;
  status: string;
  engine: string | null;
  source: string | null;
  domain: string | null;
  domainHttps: boolean;
  lastDeploy: {
    id: string;
    status: string;
    commitMessage: string | null;
    createdAt: Date;
  } | null;
  /** Problems that need attention, worst first. */
  issues: ServiceIssue[];
  serverId: string;
  serverName: string;
  /** An app's other servers: it runs there too (load balancing, Closest server or copies). */
  alsoOn: {
    id: string;
    name: string;
  }[];
  /** How the app reaches its other servers, with each one's state; null on a single server. */
  spread: CardSpread | null;
  /** Services of the environment this one references in its variables. */
  uses: ServiceUse[];
  /** Where it keeps its data, with sizes when measured. */
  volumes: CardVolume[];
};

/** Back up now with other settings than the saved ones, for that backup only. */
export type BackupChoice = {
  /** The main bucket (null: none) and more buckets for copies. */
  s3DestinationId?: string | null;
  copies?: string[];
  /** A copy stays on the server (only with a bucket). */
  local?: boolean;
  users?: boolean;
  /** false: not encrypted, though a passphrase is set. */
  encrypt?: boolean;
};

export type BackupOption = {
  key: string;
  kind: "volume" | "db" | "dir";
  name: string;
  detail: string;
  containers: string[];
};

export type ContainerDetails = {
  id: string;
  name: string;
  composeService: string;
  image: string;
  imageId: string;
  state: string;
  startedAt: string | null;
  finishedAt: string | null;
  exitCode: number | null;
  oomKilled: boolean;
  error: string | null;
  restarts: number;
  restartPolicy: string;
  createdAt: string;
  deployment: string;
  health: {
    status: string;
    failingStreak: number;
    last: {
      exitCode: number;
      output: string;
      at: string;
    } | null;
  } | null;
  command: string | null;
  workingDir: string | null;
  user: string | null;
  envKeys: string[];
  resources: {
    cpu: number;
    memory: number;
    memoryLimit: number | null;
  } | null;
  networks: {
    name: string;
    ip: string | null;
    aliases: string[];
  }[];
  ports: {
    container: string;
    published: string[];
  }[];
  mounts: {
    type: "image" | "volume" | "bind" | "tmpfs" | "npipe" | "cluster";
    source: string;
    destination: string;
    readOnly: boolean;
  }[];
};

export type Cell = string | null;

/** versions: per document, what an edit of it sends back so a document changed since is not overwritten. */
export type DocumentsPage = {
  documents: string[];
  versions: string[];
  total: number | null;
  totalCapped: boolean;
};

type TableInfo = {
  schema: string | null;
  name: string;
  kind: string;
  rows: number | null;
  bytes: number | null;
};

export type ExplorerOverview = {
  databases: {
    name: string;
    size: number | null;
  }[];
  database: string;
  schemas: string[];
  tables: TableInfo[];
  engine: string;
  family: "sql" | "mongo" | "kv";
};

export type ExplorerQueryResult = {
  result:
    | {
        kind: "rows";
        columns: string[];
        rows: Cell[][];
        truncated: boolean;
        rowCount: number | null;
      }
    | {
        kind: "documents";
        documents: string[];
        truncated: boolean;
      }
    | {
        kind: "done";
        affected: number | null;
        message: string | null;
      }
    | {
        kind: "value";
        value: string;
      }
    | {
        kind: "text";
        text: string;
      }
    | null;
  error: string | null;
  ms: number;
};

export type KeyInfo = {
  key: string;
  type: string;
  ttl: number;
  size: number;
};

export type KeyValue = {
  key: string;
  type: string;
  /** Milliseconds; -1 never expires, -2 gone. */
  ttl: number;
  size: number;
  /** Where the next page starts ("0": no more). */
  next: string;
  /** string: [value]; hash: [field, value]; list: [index, value]; set: [member]; zset: [member, score]; stream: [id, fields]. */
  entries: string[][];
  truncated: boolean;
};

export type RowsPage = {
  columns: string[];
  rows: Cell[][];
  total: number | null;
  totalCapped: boolean;
  truncated: boolean;
};

type ColumnInfo = {
  name: string;
  type: string;
  nullable: boolean;
  default: string | null;
  primaryKey: boolean;
};

type IndexInfo = {
  name: string;
  definition: string;
  unique: boolean;
  primary: boolean;
};

export type Structure = {
  columns: ColumnInfo[];
  indexes: IndexInfo[];
};

export type ListeningPort = {
  port: number;
  protocol: "tcp" | "udp";
};

export type PublishedPort = {
  host: number;
  container: number;
  protocol: "tcp" | "udp";
  bindAddress: BindAddress;
  /** Address to reach it: "localhost" when bound to 127.0.0.1, else the server's public IP (or host name). */
  address: string;
  /** Ready-to-show "address:port". */
  label: string;
  /** http:// link for TCP ports, null for UDP. */
  url: string | null;
};

type ProxyRedirect = {
  from: string;
  to: string;
  permanent?: boolean;
};

/**
 * Per-service HTTP options applied in the service's nginx site. Every field is
 * optional; leaving it out keeps the server-wide default behaviour.
 */
export type ServiceProxyConfig = {
  /** Largest request body, like "100m". Overrides the server default. */
  maxBodySize?: string | null;
  /** Seconds to wait for the app to accept a connection. */
  connectTimeout?: number | null;
  /** Seconds a read or write to the app may take (long polling, SSE, uploads). */
  readTimeout?: number | null;
  /** Upgrade connections to WebSockets (default on). */
  websockets?: boolean;
  /** Buffer responses (default on). Turn off for streaming and server-sent events. */
  buffering?: boolean;
  /** How visitors are spread over the replicas. Older configs only have `sticky` (see balancingOf). */
  balancing?: "round-robin" | "least-busy" | "sticky" | "main-first";
  /** Saved before `balancing`: true is the "sticky" strategy. */
  sticky?: boolean;
  /**
   * HTTP Basic Auth. nginx and Traefik verify the apr1 hash; Caddy needs bcrypt,
   * which is stored too whenever a password is set (older configs lack it).
   */
  basicAuth?: {
    username: string;
    passwordHash: string;
    bcryptHash?: string | null;
  } | null;
  /** Login wall: only members who may reach the project get in, after signing in to Serve. */
  login?: boolean;
  /** Guest logins: people without a Serve account sign in on the wall's page with these (bcrypt hashes). */
  guests?: {
    id: string;
    email: string;
    hash: string;
  }[];
  /** Only these IPs / CIDR ranges may connect. */
  allow?: string[];
  /** These IPs / CIDR ranges are refused. */
  deny?: string[];
  /** Extra response headers. */
  headers?: {
    name: string;
    value: string;
  }[];
  /** Adds X-Content-Type-Options, Referrer-Policy, X-Frame-Options (and HSTS over HTTPS). */
  securityHeaders?: boolean;
  /** CORS: "*" or exact origins like https://app.example.com. */
  corsOrigins?: string[];
  /** Redirect between www and the bare domain when both are added to this service. */
  wwwRedirect?: "none" | "to-apex" | "to-www";
  /** Compress responses (default on). */
  gzip?: boolean;
  /** Paths answered with a redirect: an exact path to another path or URL (308 permanent, 307 not). */
  redirects?: ProxyRedirect[];
  /** Long browser caching for static files (css, js, images, fonts). */
  cacheStatic?: boolean;
  /** Raw nginx directives inside the service's location block. Root admins only. */
  customDirectives?: string | null;
  /** Raw Caddyfile directives inside the service's route block. Root admins only. */
  caddyDirectives?: string | null;
  /** Extra Traefik middlewares (YAML map of name → middleware) attached to the service's routers. Root admins only. */
  traefikMiddlewares?: string | null;
};

/** What the registry has for each image a service runs: a newer build of the same tag, a newer version tag. */
export type ImageCheck = {
  checkedAt: string;
  images: {
    ref: string;
    /** The stack service that runs it (null: the service itself). */
    composeService: string | null;
    /** The registry has another build of this tag than the one running. */
    newerBuild: boolean;
    /** The registry's digest of the tag, so a later build is told apart from one already reported. */
    digest: string | null;
    /** A higher version tag of the same form (9-alpine after 8-alpine), or null. */
    newerVersion: string | null;
    /** The highest tag on the same line (5.3.2 after 5.3.1) that Update image writes into the stack's file. */
    smallUpdate?: string | null;
    /** For a newer build of a tag such as latest: the version that runs, and the one the build is, when the registry tells. */
    from?: string | null;
    to?: string | null;
    error: string | null;
  }[];
  /** What was last notified, so the same finding is not notified again. */
  notified?: string;
};

export type RemovedContainerRow = {
  id: string;
  containerId: string;
  deploymentId: string | null;
  name: string;
  image: string;
  exitCode: number | null;
  oomKilled: boolean;
  startedAt: Date;
  removedAt: Date;
};

export type MainServerResult = {
  /** Names whose DNS the user manages: point them at this IP. */
  manual: {
    hostname: string;
    ip: string;
  }[];
  warnings: string[];
};

export type MonitorSummary = {
  monitor: {
    enabled: boolean;
    kind: "http" | "container";
    status: "pending" | "down" | "up" | "paused";
    url: string | null;
    path: string;
    expectedStatus: string;
    keyword: string | null;
    intervalSeconds: number;
    timeoutMs: number;
    failureThreshold: number;
    lastCheckedAt: string | null;
    lastLatencyMs: number | null;
    lastError: string | null;
  } | null;
  bars: DayBar[];
  uptime: {
    day: number | null;
    month: number | null;
    quarter: number | null;
  };
  /** Average response time per 30 minutes over the last 24 hours. */
  latency: {
    t: number;
    v: number | null;
  }[];
  incidents: IncidentRow[];
};

export type ServiceStatus = "idle" | "building" | "deploying" | "running" | "stopped" | "failed" | "crashed" | "restarting";

type DeploymentTrigger = "manual" | "webhook" | "rollback" | "redeploy" | "create" | "deploy-hook" | "api" | "cli";

export type OverviewData = {
  monitoring: MonitorSummary;
  /** Its server records CPU and memory (the Resources charts). */
  metrics: boolean;
  projectId: string;
  orgId: string;
  service: {
    id: string;
    name: string;
    slug: string;
    type: "app" | "compose";
    status: ServiceStatus;
    autoDeploy: boolean;
    previewsEnabled: boolean;
    isPreview: boolean;
    createdAt: string;
    port: number | null;
    replicas: number;
    /** Servers the app runs on (its own and the extra ones): each runs every replica. */
    serverCount: number;
    restartPolicy: RestartPolicy;
    cpuLimit: number | null;
    memoryLimit: number | null;
    /** Services in the compose file (stacks from git too, whose source is the repository). */
    composeServiceCount: number;
    /** What other services of the environment connect to: a stack answers per service (none when isolated). */
    privateAddresses: {
      name: string | null;
      address: string;
    }[];
    /** Registry images it runs that have a newer build or version (none for images Serve builds). */
    imageCheck: ImageCheck | null;
    volumes: number;
    healthcheckPath: string | null;
    builder: "auto" | "dockerfile" | "nixpacks" | "railpack" | "buildpacks" | "static" | null;
    rootDir: string | null;
    source:
      | {
          kind: "git";
          repository: string;
          branch: string;
          image?: undefined;
          base?: undefined;
          template?: undefined;
          mode?: undefined;
          path?: undefined;
          services?: undefined;
        }
      | {
          kind: "image";
          image: string;
          repository?: undefined;
          branch?: undefined;
          base?: undefined;
          template?: undefined;
          mode?: undefined;
          path?: undefined;
          services?: undefined;
        }
      | {
          kind: "dockerfile";
          base: string | null;
          repository?: undefined;
          branch?: undefined;
          image?: undefined;
          template?: undefined;
          mode?: undefined;
          path?: undefined;
          services?: undefined;
        }
      | {
          kind: "upload";
          repository?: undefined;
          branch?: undefined;
          image?: undefined;
          base?: undefined;
          template?: undefined;
          mode?: undefined;
          path?: undefined;
          services?: undefined;
        }
      | {
          kind: "compose";
          template: string | null;
          mode: "git" | "inline";
          path: string;
          services: string[];
          repository?: undefined;
          branch?: undefined;
          image?: undefined;
          base?: undefined;
        }
      | null;
  };
  server: {
    id: string;
    name: string;
    isLocal: boolean;
  };
  environment: string;
  current: {
    createdAt: string;
    startedAt: string | null;
    finishedAt: string | null;
    commitUrl: string | null;
    id: string;
    status: DeploymentStatus;
    trigger: DeploymentTrigger;
    commitSha: string | null;
    commitMessage: string | null;
    commitAuthor: string | null;
    branch: string | null;
    image: string | null;
    error: string | null;
    userName: string | null;
  } | null;
  latest: {
    createdAt: string;
    startedAt: string | null;
    finishedAt: string | null;
    commitUrl: string | null;
    id: string;
    status: DeploymentStatus;
    trigger: DeploymentTrigger;
    commitSha: string | null;
    commitMessage: string | null;
    commitAuthor: string | null;
    branch: string | null;
    image: string | null;
    error: string | null;
    userName: string | null;
  } | null;
  recent: {
    createdAt: string;
    startedAt: string | null;
    finishedAt: string | null;
    commitUrl: string | null;
    id: string;
    status: DeploymentStatus;
    trigger: DeploymentTrigger;
    commitSha: string | null;
    commitMessage: string | null;
    commitAuthor: string | null;
    branch: string | null;
    image: string | null;
    error: string | null;
    userName: string | null;
  }[];
  successRate: number | null;
  deploymentCount: number;
  domains: {
    id: string;
    hostname: string;
    secure: boolean;
    tunnel: boolean;
    generated: boolean;
    primary: boolean;
    port: number | null;
    composeService: string | null;
  }[];
  redirects: number;
  wall: string | null;
  published: PublishedPort[];
  counts: {
    variables: number;
    tasks: number;
    shared: number;
  };
};

export type PreviewRow = {
  id: string;
  pr: number;
  status: string;
  branch: string | null;
  url: string | null;
  createdAt: string;
  database: boolean;
  deployment: {
    id: string;
    status: string;
    title: string | null;
    sha: string | null;
    createdAt: string;
  } | null;
};

export type ScanView = {
  state: "pending" | "running" | null;
  images: {
    composeService: string | null;
    image: string;
    scannedAt: string | null;
    error: string | null;
    counts: {
      critical: number;
      high: number;
      medium: number;
      low: number;
      unknown: number;
      fixable: number;
      urgent: number;
    } | null;
    findings: Finding[];
  }[];
};

export type ServiceLive = {
  previews: {
    id: string;
    pr: number;
    status: ServiceStatus;
    currentDeploymentId: string | null;
    deployments: {
      id: string;
      serviceId: string;
      status: DeploymentStatus;
      trigger: DeploymentTrigger;
      commitSha: string | null;
      commitMessage: string | null;
      commitAuthor: string | null;
      branch: string | null;
      createdAt: Date;
      startedAt: Date | null;
      finishedAt: Date | null;
    }[];
    containers:
      | never[]
      | {
          id: string;
          name: string;
          state: string;
          status: string;
          deployment: string | null;
        }[];
  }[];
  status: string;
  currentDeploymentId: string | null;
  /** Settings changed since the running deployment: a redeploy applies them. Null when unknown. */
  pendingChanges: boolean | null;
  domains: {
    id: string;
    hostname: string;
    https: boolean;
    redirectTo: string | null;
    generated: boolean;
    primary: boolean;
    createdAt: string;
  }[];
  deployments: {
    id: string;
    status: DeploymentStatus;
    trigger: DeploymentTrigger;
    commitSha: string | null;
    commitMessage: string | null;
    commitAuthor: string | null;
    branch: string | null;
    image: string | null;
    /** A compose deployment recorded what it ran: it can be rolled back to. */
    snapshot: boolean;
    error: string | null;
    createdAt: Date;
    startedAt: Date | null;
    finishedAt: Date | null;
    userName: string | null;
  }[];
  containers: {
    /** Set for a replica on one of the app's extra servers (null on its own server). */
    server: {
      id: string;
      name: string;
    } | null;
    id: string;
    name: string;
    state: string;
    status: string;
    image: string;
    deployment: string | null;
    composeService: string | null;
  }[];
};

export type ComposeVolumeUsage = {
  volume: string;
  dockerName: string;
  exists: boolean;
  size: number | null;
  containers: number;
};

/**
 * Build once, run on many servers. A service keeps its own server (the primary:
 * it owns the domains' certificates, tunnels, logs and metrics). Optionally it
 * builds on another server and runs on extra servers; a registry carries the
 * image between them.
 */
export type Distribution = {
  buildServerId: string | null;
  registryId: string | null;
  repository: string | null;
  tag: string | null;
  tagLatest: boolean;
  extraServerIds: string[];
  /** Load balancing over the extra servers: true, false, or null when never chosen (off). */
  loadBalance: boolean | null;
};

/** Why a copy gets no traffic, or null when it does. */
export type CopyProblem = "down" | "network" | "address" | "deploy";

export type DatabaseAccessView = {
  hideSecrets: boolean;
  viewerIp: string | null;
  engine: {
    label: string;
    port: number;
  };
  database: {
    publicPort: number | null;
    publicBind: BindAddress;
    publicAllow: string[];
    publicUrl: string | null;
    publicAddress: string;
  };
  domain:
    | {
        supported: boolean;
        directSupported: boolean;
        publicIp: string | null;
        allow: string[];
        via: "tunnel" | "direct";
        tunnels: {
          id: string;
          label: string;
        }[];
        tunnelCommand: string | null;
        localUrl: string;
        hostname: string | null;
        port: number | null;
        url: string | null;
        unreachable: boolean;
        certificate: {
          status: CertificateStatus;
          error: string | null;
        } | null;
        engine: DbEngine;
        engineLabel: string;
      }
    | undefined;
  tunnels: {
    id: string;
    label: string;
  }[];
  pooler: {
    open: boolean;
    port: number | null;
    bind: BindAddress;
    allow: string[];
    domain: string | null;
    via: "tunnel" | "direct";
    tunnelCommand: string | null;
    url: string | null;
    certificates: {
      serverId: string;
      status: CertificateStatus;
    }[];
    unreachable: {
      id: string;
      server: string;
      reason: "no-ip" | "blocked";
    }[];
    servers: number;
    domainNeedsTls: boolean;
    engine: string;
  } | null;
  replicas: {
    open: boolean;
    port: number | null;
    bind: BindAddress;
    allow: string[];
    domain: string | null;
    via: "tunnel" | "direct";
    tunnelCommand: string | null;
    url: string | null;
    certificates: {
      serverId: string;
      status: CertificateStatus;
    }[];
    unreachable: {
      id: string;
      server: string;
      reason: "no-ip" | "blocked";
    }[];
    servers: number;
    domainNeedsTls: boolean;
    engine: string;
  } | null;
  privateHost: string;
};

/** What the last applied serve.json controls on a service (see src/lib/serve-config.ts). */
export type ServiceConfigFile = {
  /** Path of the file in the repository or upload, like serve.json or apps/web/serve.json. */
  path: string;
  /** The file as applied: shown in the dashboard, and used to put its values back. */
  text: string;
  appliedAt: string;
  deploymentId: string;
  commitSha: string | null;
  /** Settings it set, with the file's values: the dashboard shows when one was changed since. */
  settings: {
    field: string;
    value: unknown;
  }[];
  /** Container paths of the volumes and files it mounts. */
  mounts: string[];
  /** Names of the tasks it defines. */
  tasks: string[];
  /** Variables it requires a value for. */
  required: string[];
  /** The environment it was applied for, and the blocks merged in ("environments.staging", "previews"). */
  environment: string;
  blocks: string[];
  /** Variables it sets values for: removed again when a later file no longer lists them. */
  variables: string[];
  /** Variables it has Serve generate once (secrets; kept when the file stops listing them). */
  generated: string[];
  /** HTTP options it sets, and those an earlier file set that go back to their defaults. */
  httpKeys: string[];
  httpDropped: string[];
  variableValues?: Record<
    string,
    {
      value: string;
      build: boolean;
      runtime: boolean;
    }
  >;
  taskValues?: Record<
    string,
    {
      schedule: string;
      command: string;
      timeoutSeconds: number;
      enabled: boolean;
      composeService: string | null;
    }
  >;
  httpValues?: Record<string, unknown>;
  monitorValues?: Record<string, unknown>;
};

export type DatabaseUserRow = {
  username: string;
  /** Serve set its access or password (from the Users page). */
  managed: boolean;
  /** Serve has its password, so its connection URL can be shown. */
  knowsPassword: boolean;
  /** Serve's own login, a branch's login or one of the engine's: not changed here. */
  protectedReason: string | null;
  access: "owner" | "read" | "readwrite" | null;
  databases: string[];
  createdAt: string | null;
};

export type DatabaseUserAccess = "owner" | "read" | "readwrite";

/** Per-server thresholds for resource alerts. */
export type ServerAlertConfig = {
  enabled: boolean;
  /** Disk use (percent) for a warning and for a critical alert. */
  diskWarn: number;
  diskCritical: number;
  /** Memory use (percent). */
  memory: number;
  /** CPU use (percent), sustained for cpuMinutes. */
  cpu: number;
  cpuMinutes: number;
};

export type CleanupRun = {
  at: string;
  trigger: "manual" | "schedule" | "disk";
  reclaimed: number;
  durationMs: number;
  error?: string | null;
  /** Server the run cleaned (missing on runs from before multi-server: the local server). */
  serverId?: string;
  serverName?: string;
};

/** Docker's disk use by kind. A kind is null when Docker took too long to count it (volumes on a busy server can). */
export type DockerUsage = {
  /** False when Docker did not answer at all. */
  reachable: boolean;
  images: {
    count: number;
    size: number;
    unused: number;
  } | null;
  containers: {
    count: number;
    size: number;
  } | null;
  volumes: {
    count: number;
    size: number;
  } | null;
  buildCache: {
    count: number;
    size: number;
  } | null;
  /** Kinds Docker answered with an error (null above means it took too long). */
  failed: string[];
};

export declare const hostInfo: () => Promise<{
  name: string;
  os: string;
  kernel: string;
  arch: string;
  cpus: number;
  memory: number;
  docker: string | null;
  compose: string | null;
  buildx: string | null;
  storageDriver: string | null;
  dockerRoot: string | null;
  containers: {
    total: number;
    running: number;
  };
  images: number;
  upSince: string | null;
}>;

export type ServerHealth = {
  docker: boolean;
  proxy: boolean;
  worker: boolean;
  reachable: boolean;
  diskPercent: number;
  issues: string[];
};

export type MeshPeerView = {
  serverId: string;
  name: string;
  address: string;
  endpoint: string | null;
  /** Seconds since the epoch; 0 = never. */
  latestHandshake: number;
  rx: number;
  tx: number;
  state: "ready" | "error" | "starting" | "off";
  message: string | null;
  /** It has no public address: it connects out and cannot be dialed. */
  nat: boolean;
  /** Both servers have no public address and meet through Tailscale. */
  tailnet: boolean;
};

export type MeshOverview = {
  enabled: boolean;
  /** Every private network, with the servers in each. */
  networks: MeshNetworkView[];
  state: "ready" | "error" | "starting" | "off" | null;
  message: string | null;
  endpoint: string | null;
  port: number | null;
  address: string | null;
  /** The agent's last report; null when the server could not be read or the agent has not reported. */
  agent: {
    mode: "kernel" | "userspace";
    updatedAt: number;
    error: string | null;
    ok: boolean;
    firewall: string;
    hash: string;
  } | null;
  /** Agent report older than 30 seconds: it stopped. */
  stale: boolean;
  peers: MeshPeerView[];
  /** Services on other servers that this server's environments use, by the names they answer to here. */
  reachable: {
    ip: string;
    names: string[];
    serviceName: string;
    serverName: string;
    href: string | null;
  }[];
  addresses: {
    ip: string;
    kind: "service" | "environment";
    name: string;
    projectName: string | null;
    environmentName: string | null;
    href: string | null;
    /** Handed out but not used right now (the environment runs on one server only). */
    idle: boolean;
  }[];
};

export type ProxyChange = {
  id: string;
  note: string;
  by: string | null;
  at: string;
  diff: DiffLine[];
};

export type ContainerKind = "service" | "system" | "unmanaged";

export type ContainerRow = {
  id: string;
  name: string;
  image: string;
  state: string;
  status: string;
  created: number;
  ports: string[];
  kind: ContainerKind;
  /** What Serve knows about it: the service it belongs to or its role. */
  role: string | null;
  service: {
    id: string;
    name: string;
    projectId: string;
    projectName: string;
    organizationName: string;
  } | null;
  composeService: string | null;
  /** Replaced by a Serve service that took over its data: kept, stopped, for a rollback. */
  retired: boolean;
};

export type ServerStatus = "pending" | "validating" | "ready" | "unreachable" | "error";

/** What a server's page shows about Tailscale: the device as the API shows it now, and whether the dashboard reaches it. */
export type TailscaleView = {
  tailnetId: string | null;
  tailnetName: string | null;
  /** Added through Tailscale: no other way in. */
  only: boolean;
  /** A join command was made and has not run yet. */
  waiting: boolean;
  address: string | null;
  dnsName: string | null;
  online: boolean | null;
  lastSeen: string | null;
  /** The API's answer was read now (else the values are from the last check). */
  live: boolean;
  error: string | null;
  /** From the dashboard: the server's SSH port at its Tailscale address answers. Null: not checked. */
  reach: {
    ok: boolean;
    hint: string | null;
  } | null;
  hasDevice: boolean;
};

type OsPackage = {
  name: string;
  current: string | null;
  next: string | null;
  docker: boolean;
};

/** Operating system updates of a server: the last check, and the last install with its log. */
export type OsUpdates = {
  checkedAt: string | null;
  manager: "apt" | "dnf" | "yum" | "zypper" | "pacman" | "apk" | null;
  packages: OsPackage[];
  rebootRequired: boolean;
  error: string | null;
  run: {
    state: "running" | "failed" | "success";
    startedAt: string;
    finishedAt: string | null;
    what: string[] | "all";
    error: string | null;
    log: string;
  } | null;
  /** Last time the organization was told about updates. */
  notifiedAt?: string | null;
};

export type ServerInfo = {
  os?: string;
  kernel?: string;
  arch?: string;
  cpus?: number;
  memory?: number;
  docker?: string | null;
  compose?: string | null;
};

export type InstanceBackup = {
  id: string;
  createdAt: string;
  finishedAt: string | null;
  status: "running" | "failed" | "success";
  trigger: "manual" | "schedule" | "update";
  filename: string | null;
  size: number | null;
  s3Key: string | null;
  s3Status: "failed" | "uploaded" | null;
  /** S3 destination the copy went to (missing on backups from before it was kept). */
  s3DestinationId?: string | null;
  error: string | null;
  version: string;
};

/** What pages need to draw the brand. Image URLs carry the content hash, so a new upload shows at once. */

type StepState = "ok" | "warn" | "fail" | "skip";

export type ConnectionStep = {
  id: "tunnel" | "proxy" | "https" | "upstream" | "dns";
  title: string;
  state: StepState;
  summary: string;
  detail?: string;
  /** DNS records to add at the registrar. */
  records?: {
    type: string;
    name: string;
    value: string;
  }[];
  /** A shell command that fixes the problem on the host. */
  command?: string;
  fix?: {
    action: "proxy" | "dns" | "ingress";
    label: string;
  };
  link?: {
    href: string;
    label: string;
  };
};

export type SecurityCheck = {
  id: string;
  title: string;
  status: "info" | "ok" | "warn";
  detail: string;
  href?: string;
  action?: string;
};

export type UpdateCheck = {
  checkedAt: string;
  latest: string | null;
  url: string | null;
  notes: string | null;
  publishedAt: string | null;
  error: string | null;
};

export type UpdateRun = {
  id: string;
  /** "rolled-back": the new version did not come up healthy and the previous one runs again. */
  state: "running" | "failed" | "success" | "backing-up" | "rolled-back";
  from: string;
  to: string;
  startedAt: string;
  finishedAt: string | null;
  /** Container that pulls the new image and restarts the stack. */
  container: string | null;
  log: string;
  /** Image references before and after, so a rollback and the clean-up know what to keep. */
  previousImage?: string | null;
  image?: string | null;
};

export type EditorService = {
  id: string;
  name: string;
  project: string;
  check: "pending" | "down" | "up" | "paused" | null;
};

/** One bar; `notes` are the incidents that touched the day, with the level each one gave it. */
type DayView = {
  day: string;
  level: StatusLevel;
  uptime: number | null;
  notes: {
    title: string;
    level: StatusLevel;
  }[];
};

export type ComponentView = {
  id: string;
  name: string;
  description: string | null;
  level: StatusLevel;
  /** Over the days the bars cover. */
  uptime: number | null;
  /** Average response time over the last day, in ms. */
  latency: number | null;
  /** Average response time per half hour over the last day (oldest first), when the page shows it. */
  latencySeries: (number | null)[];
  monitored: boolean;
  bars: DayView[];
};

export type NoticeView = {
  id: string;
  /** "outage" is one an uptime check found on its own. */
  kind: "maintenance" | "incident" | "outage";
  title: string;
  impact: IncidentImpact;
  /** Shown next to the title: Investigating, Scheduled, Resolved… (in the page's words). */
  state: string;
  /** The state itself, whatever the page calls it. */
  stateKey: string;
  done: boolean;
  components: string[];
  startsAt: string | null;
  endsAt: string | null;
  resolvedAt: string | null;
  updates: {
    state: string;
    body: string;
    at: string;
  }[];
  postmortem: string | null;
};

export type StatusView = {
  name: string;
  slug: string;
  logoUrl: string | null;
  logoDarkUrl: string | null;
  /** The tab icon: the page's favicon, else its logo, else the instance's branding (iconOf). */
  iconUrl: string;
  overall: StatusLevel;
  groups: {
    name: string | null;
    components: ComponentView[];
  }[];
  active: NoticeView[];
  upcoming: NoticeView[];
  history: {
    day: string;
    notices: NoticeView[];
  }[];
  generatedAt: string;
};

type CertificateProvider = "custom" | "letsencrypt-http" | "letsencrypt-cloudflare" | "cloudflare-origin";

export type TunnelStatus = "pending" | "error" | "healthy" | "degraded" | "down";

export type EditorData = {
  page: {
    id: string;
    name: string;
    slug: string;
    domain: string | null;
    https: boolean;
    tunnelId: string | null;
    certificateId: string | null;
    visibility: StatusVisibility;
    hasPassword: boolean;
    url: string;
    dashboardUrl: string;
  };
  design: StatusDesign;
  logos: {
    logo: string | null;
    logoDark: string | null;
    favicon: string | null;
  };
  components: {
    id: string;
    serviceId: string | null;
    name: string;
    description: string | null;
    group: string | null;
  }[];
  services: EditorService[];
  notices: {
    id: string;
    kind: NoticeKind;
    title: string;
    impact: IncidentImpact;
    state: IncidentState;
    componentIds: string[];
    startsAt: string | null;
    endsAt: string | null;
    resolvedAt: string | null;
    postmortem: string | null;
    createdAt: string;
    updates: {
      id: string;
      state: string;
      body: string;
      at: string;
    }[];
  }[];
  view: StatusView;
  templates: StatusTemplate[];
  subscribers: {
    offset: number;
    hasMore: boolean;
    rows: {
      id: string;
      kind: "email" | "webhook" | "slack" | "discord";
      target: string;
      componentIds: string[];
      confirmed: boolean;
      failures: number;
      lastError: string | null;
      lastSentAt: string | null;
      createdAt: string;
    }[];
  };
  subscriberCounts: {
    confirmed: number;
    pending: number;
    byKind: Record<string, number>;
  };
  channels: {
    id: string;
    name: string;
    kind:
      | "email"
      | "webhook"
      | "slack"
      | "discord"
      | "teams"
      | "googlechat"
      | "mattermost"
      | "rocketchat"
      | "telegram"
      | "matrix"
      | "ntfy"
      | "gotify"
      | "pushover"
      | "pushbullet"
      | "pagerduty"
      | "opsgenie"
      | "twilio";
    enabled: boolean;
  }[];
  emailReady: boolean;
  subscribe: SubscribeConfig;
  subscribeOptions: {
    email: boolean;
    slack: boolean;
    discord: boolean;
    webhook: boolean;
    rss: boolean;
    components: boolean;
  };
  teamChannelIds: string[];
  domain: {
    serverIp: string | null;
    proxy: ProxyKind;
    acme: boolean;
    certificate: {
      name: string;
      status: CertificateStatus;
      error: string | null;
    } | null;
    certificates: {
      id: string;
      name: string;
      provider: CertificateProvider;
      status: CertificateStatus;
      domains: string[];
      expiresAt: string | null;
    }[];
    tunnels: {
      id: string;
      name: string;
      status: TunnelStatus;
      account: string;
    }[];
  };
};

/** What an open chat page gets while the agent works. */
export type AgentEvent =
  | {
      type: "live";
      kind: "note" | "text";
      text: string;
    }
  | {
      type: "message";
      message: AiMessageView;
    }
  | {
      type: "title";
      title: string;
    }
  | {
      type: "state";
      status: AiStatus;
      error: string | null;
      tokens: number;
      cost: number | null;
    };

export type MeshImpact = {
  consumer: string;
  consumerServer: string;
  provider: string;
  providerServer: string;
  project: string;
  /** Link to the service's variables; null for another organization's service (not openable from here). */
  href: string | null;
  variables: string[];
}[];

type ProxyTest = {
  ok: boolean;
  output: string;
  state: "failed" | "ok" | "unavailable";
};

export declare const proxyPageData: () => Promise<{
  serverId: string;
  trustedProxies: TrustedProxies | null;
  changes: ProxyChange[];
  ports: {
    proxyHttpPort: number;
    proxyHttpsPort: number;
  };
  status: {
    running: boolean;
    exists: boolean;
    image: string;
    kind: "nginx" | "caddy" | "traefik" | "none" | null;
    startedAt: string | null;
    container: string;
    ports: {
      http: number;
      https: number;
    };
  };
  test: ProxyTest;
  kind: ProxyKind;
  stopped: boolean;
  switchState: ProxySwitchState | null;
  acmeEmail: string | null;
  cloudflareAccounts: {
    id: string;
    name: string;
    provider: DnsProvider;
  }[];
  settings: {
    nginx: {
      files?: ProxyFile[];
      defaults?: ProxyDefaults;
      workerConnections?: number | null;
      /** This server's request body limit, like "100m" (DEFAULT_MAX_BODY_SIZE when unset). */
      maxBodySize?: string | null;
      keepaliveTimeout?: number | null;
      proxyConnectTimeout?: number | null;
      proxyReadTimeout?: number | null;
      gzipLevel?: number | null;
      serverTokens?: boolean;
    };
    caddy: {
      /** ACME account email; falls back to the Let's Encrypt email in Settings. */
      email?: string | null;
      files?: ProxyFile[];
      defaults?: ProxyDefaults;
      logLevel?: "DEBUG" | "INFO" | "WARN" | "ERROR";
      http3?: boolean;
      readTimeout?: number | null;
      writeTimeout?: number | null;
      idleTimeout?: number | null;
      /** Extra lines inside the global options block. */
      rawGlobal?: string | null;
    };
    traefik: {
      dashboard: {
        enabled: boolean;
        hostname: string;
        username: string;
        hasPassword: boolean;
      } | null;
      cloudflareAccountId?: string | null;
      files?: ProxyFile[];
      defaults?: ProxyDefaults;
      logLevel?: "DEBUG" | "INFO" | "WARN" | "ERROR";
      accessLog?: boolean;
      metrics?: boolean;
      acmeChallenge?: "http" | "tls" | "dns-cloudflare";
    };
  };
  customConfig: string | null;
  customFiles: ProxyFile[];
  defaults: {
    /** Serve's 404 page for unknown hosts. */
    catchAll: boolean;
    /** With the catch-all on: a 302 redirect to this URL for unknown hosts instead of the 404 page. */
    unknownRedirect: string | null;
    /** Serve's 503 page for stopped or unreachable services. */
    unavailablePage: boolean;
    /** Caddy's automatic HTTP→HTTPS redirects / a Traefik entry point redirect for every request. */
    httpsRedirect: boolean;
  };
  container: {
    image: string;
    args: string[];
    env: {
      name: string;
      hasValue: boolean;
    }[];
    volumes: string[];
    ports: string[];
    customized: boolean;
  };
  defaultImage: string;
  definition: string | null;
  maxBodySize: string;
  files: {
    label: string;
    href: string | null;
    file: string;
    kind: "service" | "custom" | "other" | "dashboard" | "main";
    serviceId: string | null;
    size: number;
    updatedAt: string;
  }[];
} | null>;

export type ConnectionReport = {
  domain: string | null;
  route: "tunnel" | "ip";
  checkedAt: string;
  steps: ConnectionStep[];
};

export type Which = "pooler" | "replicas";

export type ReplicaState = {
  id: string;
  serverId: string;
  state: "stopped" | "failed" | "copying" | "following";
  lagSeconds: number | null;
  error?: string | null;
};

export type CfDnsRecord = {
  id: string;
  type: string;
  name: string;
  content: string;
  proxied: boolean;
  proxiable: boolean;
  ttl: number;
  comment?: string | null;
  priority?: number;
  modified_on?: string;
};

export type CfSslMode = "full" | "off" | "flexible" | "strict";

export type RemoteRepo = {
  fullName: string;
  cloneUrl: string;
  defaultBranch: string;
  private: boolean;
  updatedAt: string | null;
  description: string | null;
};

export type S3Input =
  | {
      name: string;
      endpoint: string;
      bucket: string;
      accessKeyId: string;
      secretAccessKey: string;
      kind?: "s3";
      region?: string;
      pathPrefix?: string;
    }
  | {
      kind: "sftp" | "ftps" | "webdav";
      name: string;
      endpoint: string;
      bucket: string;
      accessKeyId: string;
      secretAccessKey: string;
      /** SFTP: accept the host key it shows now. FTPS and WebDAV: accept its own certificate. */
      trust?: boolean;
    };

/** Memberships after a change: a server out of a network, a network gone, or a server leaving. */
export type MeshChange =
  | {
      kind: "remove";
      networkId: string;
      serverId: string;
    }
  | {
      kind: "delete";
      networkId: string;
    }
  | {
      kind: "leave";
      serverId: string;
    }
  | {
      kind: "nat";
      serverId: string;
    };

/** `waiting`: nothing to check yet (an HTTP check of a service without a domain); not a failure. */
export type CheckResult = {
  ok: boolean;
  latencyMs: number | null;
  statusCode: number | null;
  error: string | null;
  waiting?: boolean;
};

export type BrokenReference = {
  /** Service whose variable holds the reference. */
  serviceId: string;
  serviceName: string;
  key: string;
  ref: string;
  reason: string;
  /** Moving this service too keeps the reference working. */
  fixWith: string | null;
};

/**
 * Lists the images of a saved registry and the tags of an image, for the image picker. GitHub and
 * Docker Hub have APIs that list an account's images; other registries are asked through the
 * Registry API (`_catalog`), which many turn off: then the name is typed.
 */
type ImageEntry = {
  name: string;
  ref: string;
  updatedAt: string | null;
  private: boolean | null;
};

export type ImageList = {
  images: ImageEntry[];
  listable: boolean;
  note: string | null;
};

export type TagEntry = {
  name: string;
  updatedAt: string | null;
};

export type CloneServiceResult = {
  id: string;
  name: string;
  notes: string[];
  copyingData: boolean;
};

/** `keep`: keep the stored value of that key (the editor did not receive it). */
export type VarInput = {
  key: string;
  value: string;
  buildTime: boolean;
  runtime: boolean;
  literal?: boolean;
  multiline?: boolean;
  keep?: string;
};

/** `other`: it points at another server the app runs on (`server` names it), not the main one. */
export type DnsStatus = "ok" | "unknown" | "other" | "missing" | "proxied" | "wrong";

export type Applied = {
  key: string;
  serviceId: string;
  name: string;
  action: "create" | "update" | "unchanged";
  upload: string | null;
};

export type Ownership =
  | {
      verified: true;
      via: "verified" | "root" | "cloudflare" | "off" | "exempt" | "txt";
      name?: string;
    }
  | {
      verified: false;
      recordName: string;
      recordValue: string;
    };
