import { type ActionResult, callAction } from "@/lib/call-action";
import type { CloneServiceResult, DnsStatus, VarInput } from "@/lib/api-types";
import type { DbEngine } from "@/lib/service-types";

export const createAppService = (input: {
  projectId: string;
  environmentId: string;
  name: string;
  source:
    | {
        type: "dockerfile";
        content: string;
      }
    | {
        type: "upload";
      }
    | {
        type: "git";
        repository: string;
        branch?: string;
        credentialId?: string | null;
      }
    | {
        type: "image";
        image: string;
        registryId?: string | null;
        registryUsername?: string | null;
        registryPassword?: string | null;
      };
  build?: {
    builder?: "auto" | "dockerfile" | "nixpacks" | "railpack" | "buildpacks" | "static";
    rootDir?: string;
    dockerfile?: string;
    installCommand?: string | null;
    buildCommand?: string | null;
    startCommand?: string | null;
    publishDir?: string | null;
  };
  port?: number | null;
  envVars?: {
    key: string;
    value: string;
  }[];
  /** Persistent storage set up front: named Docker volumes only (host paths need the root admin, in settings). */
  volumes?: {
    source: string;
    mountPath: string;
    kind: "volume" | "file" | "bind";
    readOnly?: boolean;
    content?: string;
    hostType?: "file" | "directory";
    create?: boolean;
    external?: boolean;
  }[];
  /** Services are never deployed on creation unless the caller asks (e.g. the API). */
  deploy?: boolean;
  /** Server to run on; defaults to the server Serve runs on. */
  serverId?: string | null;
}) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("services/createAppService", [input]);

export const createDatabaseService = (input: {
  projectId: string;
  environmentId: string;
  name: string;
  engine: "postgres" | "mysql" | "mariadb" | "mongodb" | "redis" | "valkey" | "clickhouse" | "influxdb";
  deploy?: boolean;
  version?: string;
  username?: string;
  database?: string;
  password?: string;
  serverId?: string | null;
  /** Start on the data of a database deleted with its volume kept: its engine, account and server. */
  keptId?: string;
}) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("services/createDatabaseService", [input]);

export const createComposeService = (input: {
  projectId: string;
  environmentId: string;
  name: string;
  mode: "git" | "inline";
  deploy?: boolean;
  content?: string;
  path?: string;
  source?: {
    repository: string;
    branch?: string;
    credentialId?: string | null;
  };
  template?: string;
  /** Another version of the template's app than the template has: a tag of its image. */
  version?: string;
  /** Values chosen on the configure step; anything missing is generated from the template. */
  vars?: Record<string, string>;
  /** Variables typed on the create form (stacks without a template). */
  envVars?: {
    key: string;
    value: string;
  }[];
  serverId?: string | null;
}) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("services/createComposeService", [input]);

export const updateService = (
  serviceId: string,
  input: {
    name?: string;
    /** Extra private hostname; "" or null removes it. */
    hostname?: string | null;
    autoDeploy?: boolean;
    previewsEnabled?: boolean;
    /** URL template for previews, like pr-{pr}.example.com; "" or null: generated addresses. */
    previewDomain?: string | null;
    source?:
      | {
          type: "git";
          repository: string;
          branch: string;
          credentialId?: string | null;
          /** Report deployments on their commits; left out, it stays as it was (on by default). */
          commitStatuses?: boolean;
          /** Make a GitHub deployment of each deployment; left out, it stays as it was (off by default). */
          githubDeployments?: boolean;
        }
      | {
          type: "image";
          image: string;
          registryId?: string | null;
          registryUsername?: string | null;
          registryPassword?: string | null;
        }
      | {
          type: "dockerfile";
          content: string;
        }
      | {
          type: "upload";
        };
    build?: {
      builder?: "auto" | "dockerfile" | "nixpacks" | "railpack" | "buildpacks" | "static";
      rootDir?: string;
      dockerfile?: string;
      installCommand?: string | null;
      buildCommand?: string | null;
      startCommand?: string | null;
      publishDir?: string | null;
      target?: string | null;
      buildpacksBuilder?: string | null;
      buildArgs?: {
        key: string;
        value: string;
      }[];
      noCache?: boolean;
      buildTimeoutMinutes?: number | null;
      submodules?: boolean;
      watchPaths?: string[];
    };
    runtime?: {
      entrypoint?: string[] | null;
      gpus?: number | "all" | null;
      devices?: {
        host: string;
        container?: string;
        permissions?: "rwm" | "r" | "rw";
      }[];
      ulimits?: {
        name: string;
        soft: number;
        hard: number;
      }[];
      sysctls?: Record<string, string>;
      dns?: string[];
      dnsSearch?: string[];
      dnsOptions?: string[];
      platform?: "linux/amd64" | "linux/arm64" | "linux/arm/v7" | null;
      pullPolicy?: "always" | "missing";
      port?: number | null;
      replicas?: number;
      command?: string | null;
      healthcheckPath?: string | null;
      healthcheckTimeout?: number | null;
      restartPolicy?: "always" | "no" | "unless-stopped" | "on-failure";
      crashLimit?: number | null;
      cpuLimit?: number | null;
      memoryLimit?: number | null;
      volumes?: {
        source: string;
        mountPath: string;
        kind: "volume" | "file" | "bind";
        readOnly?: boolean;
        content?: string;
        hostType?: "file" | "directory";
        create?: boolean;
        external?: boolean;
      }[];
      ports?: {
        host: number;
        container: number;
        protocol: "tcp" | "udp";
        bindAddress?: "0.0.0.0" | "127.0.0.1";
      }[];
      preDeployCommand?: string | null;
      backupBeforeDeploy?: string[];
      postDeployCommand?: string | null;
      deployStrategy?: "rolling" | "recreate";
      drainSeconds?: number | null;
      restartSchedule?: string | null;
      healthcheckPort?: number | null;
      healthcheckInterval?: number | null;
      healthcheckStartPeriod?: number | null;
      healthcheckStatus?: string | null;
      healthcheckSuccesses?: number | null;
      workingDir?: string | null;
      user?: string | null;
      stopTimeout?: number | null;
      stopSignal?: "SIGTERM" | "SIGINT" | "SIGQUIT" | "SIGHUP" | "SIGUSR1" | "SIGUSR2" | null;
      init?: boolean;
      shmSize?: number | null;
      extraHosts?: string[];
      labels?: {
        key: string;
        value: string;
      }[];
      logMaxSizeMb?: number | null;
      logMaxFiles?: number | null;
      memoryReservation?: number | null;
      cpuset?: string | null;
      cpuWeight?: number | null;
      swapLimit?: number | null;
      swappiness?: number | null;
      noNewPrivileges?: boolean;
      capDrop?: (
        | "ALL"
        | "AUDIT_WRITE"
        | "CHOWN"
        | "DAC_OVERRIDE"
        | "FOWNER"
        | "FSETID"
        | "KILL"
        | "MKNOD"
        | "NET_BIND_SERVICE"
        | "NET_RAW"
        | "SETFCAP"
        | "SETGID"
        | "SETPCAP"
        | "SETUID"
        | "SYS_CHROOT"
      )[];
      privileged?: boolean;
      capAdd?: ("AUDIT_WRITE" | "MKNOD" | "NET_BIND_SERVICE" | "NET_RAW" | "NET_ADMIN" | "SYS_ADMIN" | "SYS_PTRACE" | "SYS_TIME" | "SYS_NICE" | "SYS_RESOURCE" | "IPC_LOCK")[];
      securityOpt?: string[];
    };
    database?: {
      version?: string;
      publicPort?: number | "auto" | null;
      publicBind?: "0.0.0.0" | "127.0.0.1";
      publicAllow?: string[] | null;
      backupSchedule?: string | null;
      backupDatabases?: string[] | null;
      backupRetention?: number;
      backupRetentionS3?: number | null;
      backupLocal?: boolean;
      backupTimeoutMinutes?: number | null;
      backupLowPriority?: boolean;
      /** A new passphrase encrypts the backups from now on; null stops encrypting. */
      backupPassphrase?: string | null;
      backupVerify?: boolean;
      backupUsers?: boolean;
      backupCopyDestinationIds?: string[];
      s3DestinationId?: string | null;
    };
    compose?: {
      content?: string;
      path?: string;
      /** Stack reaches only its own services, not the rest of the environment. */
      isolated?: boolean;
      ports?: {
        service: string;
        host: number;
        container: number;
        protocol: "tcp" | "udp";
        bindAddress?: "0.0.0.0" | "127.0.0.1";
      }[];
    };
  },
) => callAction<ActionResult>("services/updateService", [serviceId, input]);

export const regenerateWebhookSecret = (serviceId: string) => callAction<ActionResult>("services/regenerateWebhookSecret", [serviceId]);

/** Remove one pull request preview (and its database copy) before the pull request closes. */
export const removePreviewService = (previewId: string) => callAction<ActionResult>("services/removePreviewService", [previewId]);

/** The repository's open pull requests, with the preview each one has, to deploy ones opened before previews were on. */
export const listOpenPullRequests = (serviceId: string) =>
  callAction<
    ActionResult<
      {
        number: number;
        title: string | null;
        branch: string;
        author: string | null;
        fork: boolean;
        url: string | null;
        updatedAt: string | null;
        previewId: string | null;
      }[]
    >
  >("services/listOpenPullRequests", [serviceId]);

/** Deploys the preview of one open pull request, read again from the provider. */
export const deployPullRequestPreview = (serviceId: string, number: number) =>
  callAction<
    ActionResult<{
      previewId: string;
      deploymentId: string | null;
    }>
  >("services/deployPullRequestPreview", [serviceId, number]);

/** Creates or updates the preview of an image app: a pull request number and the image tag it runs. */
export const deployImagePreview = (
  serviceId: string,
  input: {
    pr: number;
    tag: string;
  },
) =>
  callAction<
    ActionResult<{
      previewId: string;
      deploymentId: string | null;
    }>
  >("services/deployImagePreview", [serviceId, input]);

/** Where a service can be cloned to: the organization's projects with their environments, and its servers. */
export const cloneTargets = () =>
  callAction<
    ActionResult<{
      projects: {
        id: string;
        name: string;
        environments: {
          id: string;
          name: string;
        }[];
      }[];
      servers: {
        id: string;
        name: string;
      }[];
    }>
  >("services/cloneTargets", []);

/** Copies a service into an environment of the organization, on one of its servers. Nothing is deployed. */
export const cloneServiceAction = (
  serviceId: string,
  input: {
    name?: string;
    environmentId: string;
    serverId: string;
    copyData?: boolean;
  },
) => callAction<ActionResult<CloneServiceResult>>("services/cloneServiceAction", [serviceId, input]);

export const deployService = (serviceId: string) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("services/deployService", [serviceId]);

/** Deploy once without the build cache (fresh base images and layers). */
export const deployWithoutCache = (serviceId: string) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("services/deployWithoutCache", [serviceId]);

export const redeployDeployment = (deploymentId: string) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("services/redeployDeployment", [deploymentId]);

export const rollbackTo = (deploymentId: string) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("services/rollbackTo", [deploymentId]);

export const cancelDeployment = (deploymentId: string) => callAction<ActionResult>("services/cancelDeployment", [deploymentId]);

/**
 * Starts a queued deployment now, past its build server's limit of concurrent builds. Deployments
 * of the same service that run or wait ahead of it are cancelled: two at once would fight over the
 * service, and the newer one wins. It starts as soon as the cancelled one has stopped.
 */
export const forceStartDeployment = (deploymentId: string) => callAction<ActionResult>("services/forceStartDeployment", [deploymentId]);

export const serviceControl = (serviceId: string, command: "restart" | "start" | "stop") => callAction<ActionResult>("services/serviceControl", [serviceId, command]);

/** The compose file Serve last deployed for a stack: the user's file plus labels, networks and ports. Values stay in .env. */
export const deployedCompose = (serviceId: string) =>
  callAction<
    ActionResult<{
      content: string;
      writtenAt: string;
    } | null>
  >("services/deployedCompose", [serviceId]);

/** Restart one container of a service (for example one compose service), without a deployment. */
export const restartContainer = (serviceId: string, containerId: string, serverId?: string | null) =>
  callAction<ActionResult>("services/restartContainer", [serviceId, containerId, serverId]);

/**
 * Move a service to another server: its containers on the old server are
 * removed (data volumes stay there) and it is deployed fresh on the new one.
 */
export const moveService = (
  serviceId: string,
  serverId: string,
  opts?: {
    force?: boolean;
  },
) =>
  callAction<
    ActionResult<{
      deploymentId: string;
    }>
  >("services/moveService", [serviceId, serverId, opts]);

export const deleteService = (serviceId: string, removeVolumes: boolean, password?: string | null) =>
  callAction<
    ActionResult<{
      warning: string;
    } | null>
  >("services/deleteService", [serviceId, removeVolumes, password]);

export const saveEnvVars = (serviceId: string, input: VarInput[], redeploy: boolean) =>
  callAction<
    ActionResult<{
      deploymentId: string | null;
    }>
  >("services/saveEnvVars", [serviceId, input, redeploy]);

/**
 * Variables of one replica (number from 1), on top of the service's variables. `keep` keeps a
 * stored value the editor did not receive. An empty list removes the replica's variables.
 */
export const saveReplicaVars = (
  serviceId: string,
  replica: number,
  input: {
    key: string;
    value: string;
    keep?: string;
  }[],
  redeploy: boolean,
) =>
  callAction<
    ActionResult<{
      deploymentId: string | null;
    }>
  >("services/saveReplicaVars", [serviceId, replica, input, redeploy]);

/**
 * Variables only pull request previews get, replacing the service's variables with the same name.
 * `keep` keeps a stored value the editor did not receive. Open previews get the change at once.
 */
export const savePreviewVars = (
  serviceId: string,
  input: {
    key: string;
    value: string;
    keep?: string;
  }[],
) =>
  callAction<
    ActionResult<{
      deploymentId: string | null;
    }>
  >("services/savePreviewVars", [serviceId, input]);

export const addDomain = (
  serviceId: string,
  input: {
    hostname: string;
    port?: number | null;
    composeService?: string | null;
    https?: boolean;
    forceHttps?: boolean;
    redirectTo?: string | null;
    certificateId?: string | null;
    cloudflare?: {
      accountId: string;
      zoneId: string;
      proxied: boolean;
      createRecord: boolean;
    } | null;
    /** Route through this Cloudflare Tunnel instead of the server's public IP. */
    tunnelId?: string | null;
  },
) =>
  callAction<
    ActionResult<{
      id: string;
      warning: string | null;
    }>
  >("services/addDomain", [serviceId, input]);

/**
 * Switch how a domain is reached: through a Cloudflare Tunnel of the service's server, or
 * the server's public IP (null). Serve rewrites the DNS record it manages accordingly.
 */
export const setDomainRoute = (domainId: string, tunnelId: string | null) =>
  callAction<
    ActionResult<{
      warning: string | null;
    } | null>
  >("services/setDomainRoute", [domainId, tunnelId]);

/** Reconnect a domain that waits for a tunnel to a tunnel of its server, right now. */
export const reconnectDomainTunnel = (domainId: string) => callAction<ActionResult>("services/reconnectDomainTunnel", [domainId]);

/** Makes a domain the service's main one (SERVE_PUBLIC_URL). Applies on the next deploy. */
export const setPrimaryDomain = (domainId: string) => callAction<ActionResult>("services/setPrimaryDomain", [domainId]);

export const updateDomain = (
  domainId: string,
  input: {
    port?: number | null;
    composeService?: string | null;
    https?: boolean;
    forceHttps?: boolean;
    redirectTo?: string | null;
    certificateId?: string | null;
    /** The A record in a Cloudflare zone of the organization (public IP route): kept and proxied or not, or removed. */
    dns?: {
      accountId: string;
      zoneId: string;
      record: boolean;
      proxied: boolean;
    };
  },
) =>
  callAction<
    ActionResult<{
      warning: string;
    } | null>
  >("services/updateDomain", [domainId, input]);

/** Whether the A record Serve made for a domain is proxied by Cloudflare (orange cloud); null without one. */
export const domainRecordState = (domainId: string) =>
  callAction<
    ActionResult<{
      proxied: boolean;
    } | null>
  >("services/domainRecordState", [domainId]);

/**
 * Give a domain another name: the new one is added with the given settings (ownership, DNS record,
 * tunnel, certificate, exactly as when adding), then the old one is removed with the DNS record Serve
 * made for it. Primary stays primary. Nothing changes when the new name cannot be added.
 */
export const replaceDomain = (
  domainId: string,
  input: {
    hostname: string;
    port?: number | null;
    composeService?: string | null;
    https?: boolean;
    forceHttps?: boolean;
    redirectTo?: string | null;
    certificateId?: string | null;
    cloudflare?: {
      accountId: string;
      zoneId: string;
      proxied: boolean;
      createRecord: boolean;
    } | null;
    /** Route through this Cloudflare Tunnel instead of the server's public IP. */
    tunnelId?: string | null;
  },
) =>
  callAction<
    ActionResult<{
      id: string;
      warning: string | null;
    }>
  >("services/replaceDomain", [domainId, input]);

export const removeDomain = (domainId: string, deleteDns: boolean) =>
  callAction<
    ActionResult<{
      warning: string;
    } | null>
  >("services/removeDomain", [domainId, deleteDns]);

export const generateDomain = (serviceId: string) => callAction<ActionResult>("services/generateDomain", [serviceId]);

export const createBackup = (
  serviceId: string,
  target?: string | null,
  opts?: {
    databases?: string[] | null;
    choice?: {
      s3DestinationId?: string | null;
      copies?: string[];
      local?: boolean;
      users?: boolean;
      encrypt?: boolean;
    };
  },
) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("services/createBackup", [serviceId, target, opts]);

/** The databases a backup of this service can take, and the ones its backups take now. */
export const backupDatabaseChoices = (serviceId: string) =>
  callAction<
    ActionResult<
      | {
          supported: boolean;
          databases: never[];
          selected: null;
          main: string;
          engine?: undefined;
        }
      | {
          supported: boolean;
          databases: string[];
          selected: string[] | null;
          main: string;
          engine: DbEngine;
        }
    >
  >("services/backupDatabaseChoices", [serviceId]);

/** What a restore can choose from: the backup's databases and tables, and where else it can go. */
export const restoreChoices = (backupId: string, passphrase?: string) =>
  callAction<
    ActionResult<
      | {
          encrypted: boolean;
          existing: string[];
          unreadable: string | null;
          main: string;
          service: {
            id: string;
            name: string;
          };
          others: {
            id: string;
            name: string;
            project: string;
            running: boolean;
            database: string;
          }[];
          /** name: as the dump calls it ("" for its unnamed database); label: what to show. */
          databases: {
            name: string;
            label: string;
            tables: string[];
          }[];
          /** Whether tables can be chosen (Postgres, MySQL, MariaDB). */
          tables: boolean;
        }
      | {
          encrypted: boolean;
          existing: string[];
          unreadable: string | null;
          main: string;
          service: {
            id: string;
            name: string;
          };
          others: {
            id: string;
            name: string;
            project: string;
            running: boolean;
            database: string;
          }[];
          databases: never[];
          tables: boolean;
        }
    >
  >("services/restoreChoices", [backupId, passphrase]);

export const restoreFromBackup = (
  backupId: string,
  opts?: {
    backupFirst?: boolean;
    users?: boolean;
    into?: string;
    databases?: string[];
    renames?: Record<string, string>;
    tables?: string[];
    passphrase?: string;
  },
) => callAction<ActionResult>("services/restoreFromBackup", [backupId, opts]);

/** Backup proof by hand: restores the backup into a throwaway database and counts what came back. */
export const testBackup = (backupId: string) => callAction<ActionResult>("services/testBackup", [backupId]);

export const deleteBackup = (backupId: string) => callAction<ActionResult>("services/deleteBackup", [backupId]);

/** Apply database config changes (version, public port) by recreating the container. */
export const applyDatabaseChanges = (serviceId: string) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("services/applyDatabaseChanges", [serviceId]);

/** Latest deployments for a list of services (used by live cards). */
export const checkDomainDns = (domainId: string) =>
  callAction<
    ActionResult<
      | {
          expected: string | null;
          main: string;
          status: DnsStatus;
          records: string[];
          origin?: undefined;
          server?: undefined;
        }
      | {
          expected: string | null;
          main: string;
          server?: string;
          status: DnsStatus;
          records: string[];
          origin: string[];
        }
      | {
          expected: string | null;
          main: string;
          status: DnsStatus;
          records: string[];
          origin: string[] | undefined;
          server?: undefined;
        }
      | {
          expected: string | null;
          main: string;
          status: DnsStatus;
          records: string[];
          server: string;
          origin?: undefined;
        }
    >
  >("services/checkDomainDns", [domainId]);

/**
 * Point a domain's DNS at the app's main server, when its record points at another server the app
 * runs on (made by hand, or left from before a switch). Only through the connected Cloudflare
 * account of its zone, and only records that point at one of the app's servers.
 */
export const pointDomainAtMain = (domainId: string) => callAction<ActionResult>("services/pointDomainAtMain", [domainId]);

export const retryCertificate = (domainId: string) => callAction<ActionResult>("services/retryCertificate", [domainId]);

/** Look for newer builds and versions of the service's registry images now, instead of at the daily round. */
export const checkImageUpdatesNow = (serviceId: string) => callAction<ActionResult>("services/checkImageUpdatesNow", [serviceId]);

/**
 * Deploy again, pulling every image: the newer build of each tag replaces the running one. Small
 * version updates the last check found are written into the stack's compose file first.
 */
export const updateServiceImages = (serviceId: string) =>
  callAction<
    ActionResult<{
      deploymentId: string;
    }>
  >("services/updateServiceImages", [serviceId]);

/** Scan the images the service runs now, instead of at the weekly round. */
export const scanImagesNow = (serviceId: string) => callAction<ActionResult>("services/scanImagesNow", [serviceId]);
