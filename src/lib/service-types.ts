/** A webhook Serve registered on the repository through the provider API. */
export type RepoWebhook = {
  provider: "github" | "gitlab" | "gitea" | "bitbucket" | "bitbucket-dc";
  /** Remote hook id (Bitbucket: uuid). Null when registration failed or was skipped. */
  id: string | null;
  url: string | null;
  createdAt: string;
  error?: string | null;
};

/**
 * Load balancing state of an app's copies on its extra servers, as the health checks last saw it
 * (written only when a copy goes down or comes back, so pages do not refresh on every check).
 */
/** Status groups the request log can keep: 2 for 2xx, 3 for 3xx, 4 for 4xx, 5 for 5xx. */
type StatusGroup = 2 | 3 | 4 | 5;

/** The request log of a service: every request through the proxy that matches, kept for some days. */
export type RequestLogConfig = {
  enabled: boolean;
  /** Days to keep; older requests are deleted. */
  days: number;
  /** Status groups to keep (other requests are only counted, as always). */
  statuses: StatusGroup[];
  /** Keep the visitor's IP address with each request. */
  ips: boolean;
};

/** Per-server result of a deployment that runs on several servers. */
export type DeploymentTarget = {
  serverId: string;
  name: string;
  primary: boolean;
  status: "pending" | "deploying" | "success" | "failed" | "skipped";
  error?: string | null;
};

type Builder = "auto" | "dockerfile" | "nixpacks" | "railpack" | "buildpacks" | "static";

export type BuildConfig = {
  builder: Builder;
  /** Directory inside the repository used as build context. */
  rootDir: string;
  /** Dockerfile path relative to rootDir. */
  dockerfile: string;
  installCommand?: string | null;
  buildCommand?: string | null;
  startCommand?: string | null;
  /** Output directory for static sites. */
  publishDir?: string | null;
  /** Docker build target stage. */
  target?: string | null;
  /** The builder image Cloud Native Buildpacks build with (default heroku/builder:24). */
  buildpacksBuilder?: string | null;
  /** Extra --build-arg values (not secret: use build-time variables for secrets). */
  buildArgs?: KeyValue[];
  /** Always build without the layer cache and pull fresh base images. */
  noCache?: boolean;
  /** Build the next deployment without cache once, then clear this flag. */
  noCacheOnce?: boolean;
  /** Abort builds that take longer (minutes). */
  buildTimeoutMinutes?: number | null;
  /** Clone Git submodules (default true). */
  submodules?: boolean;
  /** Only auto-deploy pushes that change a matching path (globs). Empty deploys every push. */
  watchPaths?: string[];
  /**
   * What "auto" builds with when there is no Dockerfile. Unset: Railpack. Apps that had deployed
   * before Railpack became the default were set to Nixpacks when Serve was updated, so they keep it.
   */
  autoBuilder?: "railpack" | "nixpacks";
};

export type KeyValue = { key: string; value: string };

export type VolumeMount = {
  /**
   * volume: a named Docker volume managed by Serve (source is its short name).
   * bind: an existing file or directory on the server (source is an absolute path).
   * file: a file whose content Serve stores and writes to the server (source is its file name).
   */
  source: string;
  mountPath: string;
  kind: "volume" | "bind" | "file";
  readOnly?: boolean;
  /** file mounts: the file content. */
  content?: string;
  /** bind mounts: what the host path is, and whether Serve creates a missing directory. */
  hostType?: "file" | "directory";
  create?: boolean;
  /**
   * volume mounts: a volume made outside Serve (a container moved into a project keeps its data
   * there). The source is the volume's own name; Serve never deletes it.
   */
  external?: boolean;
};

/** A Docker network made outside Serve that the container also joins, and the names it answers to there. */
export type OutsideNetwork = { name: string; aliases: string[] };

/** "127.0.0.1" publishes only on the server itself (e.g. localhost:3000 on a dev machine). */
export type BindAddress = "0.0.0.0" | "127.0.0.1";

export type PortMapping = {
  host: number;
  container: number;
  protocol: "tcp" | "udp";
  /** Host interface to publish on; undefined means every interface. */
  bindAddress?: BindAddress;
};

export type RestartPolicy = "always" | "unless-stopped" | "on-failure" | "no";

export type RuntimeConfig = {
  /** Port the app listens on inside the container. */
  port: number | null;
  /** false: no port stays no port (a moved container that listens on none), not the image's EXPOSE. */
  detectPort?: boolean;
  replicas: number;
  command?: string | null;
  healthcheckPath?: string | null;
  healthcheckTimeout?: number | null;
  restartPolicy: RestartPolicy;
  /**
   * With "always" or "unless-stopped": a replica that crashes this many times in a row is stopped
   * until the next deploy or start. Null: never stopped. Unset: DEFAULT_CRASH_LIMIT.
   */
  crashLimit?: number | null;
  /** CPU cores limit, e.g. 0.5 */
  cpuLimit?: number | null;
  /** Memory limit in MB. */
  memoryLimit?: number | null;
  volumes: VolumeMount[];
  ports: PortMapping[];

  /* Deploy */
  /** One-off command run from the new image before traffic switches, e.g. migrations. */
  preDeployCommand?: string | null;
  /** Database services backed up before each deploy (before the pre-deploy command); a failed backup stops the deploy. */
  backupBeforeDeploy?: string[];
  /** Command run in the new version's first container once it is live, e.g. cache warm-up. */
  postDeployCommand?: string | null;
  /** rolling: start new, then stop old (zero downtime). recreate: stop old first. */
  deployStrategy?: "rolling" | "recreate";
  /** Seconds old containers keep serving in-flight requests after the switch. */
  drainSeconds?: number | null;
  /** Cron expression for scheduled restarts. */
  restartSchedule?: string | null;

  /* Health check (deploy-time, run by Serve) */
  /** Port to probe; defaults to the app port. */
  healthcheckPort?: number | null;
  /** Seconds between probes. */
  healthcheckInterval?: number | null;
  /** Seconds to wait before the first probe. */
  healthcheckStartPeriod?: number | null;
  /** Accepted HTTP status range, e.g. "200-399". */
  healthcheckStatus?: string | null;
  /** Consecutive successful probes needed. */
  healthcheckSuccesses?: number | null;

  /* Container */
  workingDir?: string | null;
  /** User to run as, e.g. "1000:1000" or "node". */
  user?: string | null;
  /** Seconds to wait after the stop signal before killing. */
  stopTimeout?: number | null;
  stopSignal?: "SIGTERM" | "SIGINT" | "SIGQUIT" | "SIGHUP" | "SIGUSR1" | "SIGUSR2" | null;
  /** Run a tiny init as PID 1 that reaps zombies and forwards signals (default true). */
  init?: boolean;
  /** /dev/shm size in MB. */
  shmSize?: number | null;
  /** "hostname:ip" entries added to /etc/hosts. */
  extraHosts?: string[];
  labels?: KeyValue[];
  /** Container log rotation. */
  logMaxSizeMb?: number | null;
  logMaxFiles?: number | null;
  /** Soft memory reservation in MB. */
  memoryReservation?: number | null;
  /** CPU cores the container may use, like "0-3" or "0,2". */
  cpuset?: string | null;
  /** Share of CPU time when the server is busy (Docker's --cpu-shares, default 1024). */
  cpuWeight?: number | null;
  /** Swap in MB on top of the memory limit; 0 for none. Unset: Docker's default. */
  swapLimit?: number | null;
  /** 0 to 100: how readily the container's memory moves to swap (cgroup v1 servers only). */
  swappiness?: number | null;
  /** Processes cannot gain rights (setuid binaries) after the start. */
  noNewPrivileges?: boolean;
  /** Linux capabilities taken away from Docker's defaults, or ALL. */
  capDrop?: string[];
  /** Root organization only. */
  privileged?: boolean;
  capAdd?: string[];
  /** --security-opt values (AppArmor, seccomp, SELinux profiles). Root organization only. */
  securityOpt?: string[];
  /** Replaces the image's entrypoint; unset or null keeps it. */
  entrypoint?: string[] | null;
  /** NVIDIA GPUs: "all" or a count. Root organization only. */
  gpus?: "all" | number | null;
  /** Host devices passed into the container. Root organization only. */
  devices?: DeviceMapping[];
  ulimits?: Ulimit[];
  /** Namespaced kernel parameters (net.*, kernel.shm*, kernel.msg*, kernel.sem, fs.mqueue.*). */
  sysctls?: Record<string, string>;
  /** DNS servers (IP addresses), search domains and resolver options like ndots:2. */
  dns?: string[];
  dnsSearch?: string[];
  dnsOptions?: string[];
  /** Image platform to pull or build; unset uses the server's own. */
  platform?: Platform | null;
  /** Image sources: pull on every deploy (default) or only when the server lacks the image. */
  pullPolicy?: "always" | "missing";
  /**
   * Networks made outside Serve that the containers join as well: a container moved into a project
   * keeps the names other containers there reach it by.
   */
  networks?: OutsideNetwork[];
};

type Platform = "linux/amd64" | "linux/arm64" | "linux/arm/v7";

type DeviceMapping = {
  /** Path on the server, under /dev. */
  host: string;
  /** Path in the container; defaults to the host path. */
  container?: string;
  permissions?: "rwm" | "r" | "rw";
};

type Ulimit = { name: string; soft: number; hard: number };

export type DbEngine = "postgres" | "mysql" | "mariadb" | "mongodb" | "redis" | "valkey" | "clickhouse" | "influxdb";

/** Engines whose data Serve can show and branch. InfluxDB has its own web page for its data. */
export const hasDataTools = (engine: string | null | undefined) => engine !== "influxdb";

/** Automatic backups of one database container in a compose stack. */
export type ComposeBackupConfig = {
  /** Cron expression; null keeps only manual backups. */
  schedule: string | null;
  retention: number;
  retentionS3?: number | null;
  s3DestinationId?: string | null;
  /** With a bucket: false keeps copies in the bucket only (not on the server). Default true. */
  local?: boolean;
  /** Minutes a dump may take before it is stopped; null for no limit. Database dumps only. */
  timeoutMinutes?: number | null;
  /** Run the dump (and its compression) at the lowest CPU priority. Database dumps only. */
  lowPriority?: boolean;
  /** Backups are encrypted with this passphrase (stored encrypted with Serve's key). */
  passphrase?: string | null;
  /** More buckets each backup is copied to, besides s3DestinationId. */
  copyDestinationIds?: string[];
};

/** Maintenance mode: the proxy answers every domain of the service with a 503 page. */
export type MaintenanceConfig = {
  enabled: boolean;
  title: string;
  message: string;
  /** IPs or CIDR ranges that still reach the app. */
  allow: string[];
  /** Retry-After header, in minutes. */
  retryAfterMinutes: number;
  /** When maintenance was last turned on (ISO). */
  since?: string | null;
};

/** Pull request previews get their own copy of a database of the environment. */
export type PreviewDatabaseConfig = {
  /** Database service copied for each preview. */
  sourceServiceId: string;
  /** Variable of the preview that receives the copy's connection URL. */
  variable: string;
  /** SQL run on the copy after the restore, e.g. to replace personal data. */
  scrubSql?: string | null;
  /**
   * "service" (default): a temporary database service per preview. "branch": a branch inside the
   * source database's own container (PostgreSQL only).
   */
  mode?: "service" | "branch";
};

/** Crashes in a row after which a replica is stopped, unless the app sets its own limit. */
export const DEFAULT_CRASH_LIMIT = 10;
