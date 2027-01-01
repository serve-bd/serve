import { type ActionResult, callAction } from "@/lib/call-action";
import type { ReplicaState, ServiceStatus } from "@/lib/api-types";

/** Saves database settings. Returns whether the running container must restart to apply them. */
export const updateDatabaseSettings = (
  serviceId: string,
  input: {
    description?: string | null;
    image?: string | null;
    initdbArgs?: string | null;
    hostAuthMethod?: "trust" | "scram-sha-256" | "md5" | null;
    charset?: string | null;
    collation?: string | null;
    initScripts?: {
      name: string;
      content: string;
    }[];
    customConfig?: string | null;
    extraArgs?: string | null;
    dataMountPath?: string | null;
    tls?: {
      enabled: boolean;
      mode?: "require" | "prefer";
    } | null;
    healthcheck?: {
      interval?: number | null;
      timeout?: number | null;
      retries?: number | null;
      startPeriod?: number | null;
    } | null;
    backupRetentionS3?: number | null;
  },
) =>
  callAction<
    ActionResult<{
      restart: boolean;
      changed: (
        | "database"
        | "image"
        | "token"
        | "password"
        | "description"
        | "username"
        | "domain"
        | "engine"
        | "version"
        | "dataMountPath"
        | "pgdata"
        | "pooler"
        | "tls"
        | "dataVolume"
        | "extraArgs"
        | "publicPort"
        | "publicBind"
        | "s3DestinationId"
        | "publicAllow"
        | "backupSchedule"
        | "backupDatabases"
        | "backupRetention"
        | "backupRetentionS3"
        | "backupLocal"
        | "backupTimeoutMinutes"
        | "backupLowPriority"
        | "backupPassphrase"
        | "backupVerify"
        | "backupUsers"
        | "backupCopyDestinationIds"
        | "domainTunnelId"
        | "initdbArgs"
        | "hostAuthMethod"
        | "charset"
        | "collation"
        | "initScripts"
        | "customConfig"
        | "healthcheck"
        | "domainOpened"
        | "branchCleanupSql"
        | "dataVolumeOwned"
        | "replica"
      )[];
    }>
  >("databases/updateDatabaseSettings", [serviceId, input]);

/**
 * Changes the password inside the running database, then stores it and restarts the
 * container so health checks, backups and ${{db.PASSWORD}} references use it.
 */
export const changeDatabasePassword = (serviceId: string, password?: string) =>
  callAction<
    ActionResult<{
      dependents: {
        id: string;
        name: string;
        status: ServiceStatus;
      }[];
    }>
  >("databases/changeDatabasePassword", [serviceId, password]);

/** The databases on a running server that can become its main one (Postgres, MySQL, MariaDB). */
export const mainDatabaseChoices = (serviceId: string) =>
  callAction<
    ActionResult<{
      databases: string[];
      main: string | null;
    }>
  >("databases/mainDatabaseChoices", [serviceId]);

/**
 * Makes another database on the server the main one: the connection URL and ${{name.DATABASE_URL}}
 * point at it (a restore that kept a dump's own database name, like ecommerce). On MySQL and
 * MariaDB the account apps connect with gets it too.
 */
export const setMainDatabase = (serviceId: string, name: string) =>
  callAction<
    ActionResult<{
      dependents: {
        id: string;
        name: string;
        status: ServiceStatus;
      }[];
    }>
  >("databases/setMainDatabase", [serviceId, name]);

/** Redeploys running services (after a database password change). */
export const redeployServices = (serviceIds: string[]) =>
  callAction<
    ActionResult<{
      queued: number;
    }>
  >("databases/redeployServices", [serviceIds]);

/** Permanently deletes a Docker volume of the service that is no longer mounted. */
export const deleteVolumeData = (serviceId: string, source: string) => callAction<ActionResult>("databases/deleteVolumeData", [serviceId, source]);

/** Imports a dump from a URL or an S3 destination, then restores it. */
export const importBackupFromRemote = (
  serviceId: string,
  input:
    | {
        kind: "url";
        url: string;
      }
    | {
        kind: "s3";
        destinationId: string;
        key: string;
      },
  backupFirst: boolean,
  users?: boolean,
  passphrase?: string,
  target?: string | null,
  intoDatabase?: string | null,
  receiveOnly?: boolean,
) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("databases/importBackupFromRemote", [serviceId, input, backupFirst, users, passphrase, target, intoDatabase, receiveOnly]);

/** Turns the PgBouncer of a PostgreSQL database on, off or to new settings. The database keeps running. */
export const setDatabasePooler = (
  serviceId: string,
  input: {
    enabled: boolean;
    mode: "session" | "transaction";
    poolSize: number;
    maxClients: number;
  },
) =>
  callAction<
    ActionResult<{
      started: boolean;
    }>
  >("databases/setDatabasePooler", [serviceId, input]);

/**
 * Sets the read replicas of a PostgreSQL database: each on the database's server or on one linked
 * to it privately. New ones are copied from the database, removed ones lose their copy and slot.
 * The database keeps running.
 */
export const setDatabaseReplicas = (
  serviceId: string,
  input: {
    serverId: string;
    id?: string;
  }[],
) =>
  callAction<
    ActionResult<{
      started: boolean;
      restarted: boolean;
    }>
  >("databases/setDatabaseReplicas", [serviceId, input]);

/** Whether the pooler runs and how the replica is doing. */
export const databaseAddonStatus = (serviceId: string) =>
  callAction<
    ActionResult<{
      pooler: string | null;
      replicas: never[] | ReplicaState[];
    }>
  >("databases/databaseAddonStatus", [serviceId]);

/** Start a read replica that is not running, on whatever server it runs. */
export const startDatabaseReplica = (serviceId: string, replicaId: string) => callAction<ActionResult>("databases/startDatabaseReplica", [serviceId, replicaId]);

/**
 * Makes a read replica the database (its server was lost, or it must move there now). The
 * database deploys on the replica's server with the replica's data; the public side of its pooler
 * and replicas is turned off, as their ports and DNS were on the old servers.
 */
export const promoteDatabaseReplica = (serviceId: string, replicaId: string) => callAction<ActionResult>("databases/promoteDatabaseReplica", [serviceId, replicaId]);
