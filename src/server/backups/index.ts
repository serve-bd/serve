import type { BackupChoice } from "@/server/queue";
import { ALL_DATABASES } from "@/lib/backup-databases";
import { POOLER_ROLE } from "@/server/databases/addon-scripts";
import { REPLICATION_USER } from "@/server/databases/replica-engines";
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { databaseContainer } from "@/server/databases/container";
import { PassThrough, Readable } from "node:stream";
import readline from "node:readline";
import zlib from "node:zlib";
import { decryptFile, ENCRYPTED_SUFFIX, encryptFile, keyHint } from "./encrypt";
import { accountsMergeSql, planSql, type SqlEngine, sqlFilterStream, sqlLineFilter } from "./sql-filter";
import { pipeline } from "node:stream/promises";
import { and, desc, eq, isNull, sql } from "drizzle-orm";
import type Docker from "dockerode";
import { execExitCode, LABEL } from "@/server/docker/client";
import { jobSignal } from "@/server/job-signal";
import { credsFromEnv, DUMP_EXTENSION, dumpCommands, engineOfImage, parseBackupKey, requirePass } from "./compose";

export { parseBackupKey };
import { dumpStorage, restoreStorage, stackStorage } from "./storage";
import { db, schema } from "@/server/db";
import { readChoice } from "@/lib/backup-databases";
import { decrypt } from "@/server/crypto";
import { serverOf } from "@/server/servers/context";
import { serverDatabases, engines, pgDbname } from "@/server/databases/engines";
import { databaseCreds } from "@/server/databases/options";
import type { DatabaseConfig } from "@/server/services/types";
import { newId } from "@/server/id";
import { paths } from "@/server/paths";
import { notify, orgOfService } from "@/server/notify";
import { storageLabel } from "@/lib/storage-kinds";
import { s3Delete, s3Download, s3Stream, s3Upload, type S3Config } from "./s3";

export async function s3For(id: string | null | undefined): Promise<(S3Config & { prefix: string; id: string }) | null> {
  if (!id) return null;
  const [row] = await db.select().from(schema.s3Destination).where(eq(schema.s3Destination.id, id));
  if (!row) return null;
  const { getSetting } = await import("@/server/settings");
  return {
    id: row.id,
    // Only the Root organization may keep storage on a private address.
    publicOnly: row.organizationId !== (await getSetting("rootOrganizationId")),
    kind: row.kind,
    hostKey: row.hostKey,
    endpoint: row.endpoint,
    region: row.region,
    bucket: row.bucket,
    accessKeyId: row.accessKeyId,
    secretAccessKey: decrypt(row.secretAccessKey),
    prefix: row.pathPrefix.replace(/^\/+|\/+$/g, ""),
  };
}

const s3Key = (prefix: string, serviceSlug: string, filename: string) => [prefix, serviceSlug, filename].filter(Boolean).join("/");

export function backupFile(serviceId: string, filename: string) {
  return path.join(paths.backups, serviceId, filename);
}

/** Appends a line to a backup's log (shown under the backup in the UI). */
export async function logLine(backupId: string, line: string) {
  const stamp = new Date().toISOString().slice(11, 19);
  await db
    .update(schema.backup)
    .set({ log: sql`right(coalesce(${schema.backup.log}, '') || ${`${stamp} ${line}\n`}, 20000)` })
    .where(eq(schema.backup.id, backupId));
}

type ServiceRow = typeof schema.service.$inferSelect;

/** A database container and the commands that dump into and restore from it. */
/**
 * `users`: also restore the dump's users and passwords. `keepNames`: every database the dump names
 * goes back into the database of that name, even when it is the only one. `databases`: only these
 * of the dump ("" is a dump's unnamed database, the backup's main one). `renames`: a database of
 * the dump restored under another name. `tables`: only these tables of the one chosen database.
 * `into`: another database service of the same engine to restore into.
 */
export type RestoreOptions = {
  users?: boolean;
  keepNames?: boolean;
  databases?: string[];
  renames?: Record<string, string>;
  tables?: string[];
  into?: string;
  /** An import of one database: restored into this database of the server (replacing it), whatever the file calls it. */
  intoDatabase?: string;
  /**
   * A whole backup restored: every database on the server (but `keep`: branches) is removed first,
   * so the server holds exactly what the backup does. When the backup has no database of the main
   * one's name, its first database becomes the main one (PostgreSQL, MySQL, MariaDB).
   */
  whole?: boolean;
  keep?: string[];
  /** Putting a safety backup back after a failed restore: no notifications of its own. */
  rollback?: boolean;
  /** Databases to empty as well (a rollback: ones the failed restore made that the safety backup lacks). */
  alsoEmpty?: string[];
  /**
   * Called once, right before the restore first changes anything, with the databases it changes
   * (null: the whole server or the whole target). A failure before it changed nothing.
   */
  onTouch?: (databases: string[] | null) => void;
  /** The passphrase of an encrypted backup made with another one (or imported). */
  passphrase?: string | null;
};

export type Commands = {
  docker: Docker;
  container: Docker.Container;
  engine: DatabaseConfig["engine"];
  backup: string;
  restore: string;
  /** Postgres: psql for plain SQL files instead of pg_restore. */
  restorePlain?: string;
  /** MongoDB: restores a backup of several databases (a packed folder of dumps). */
  restoreFolder?: string;
  /** MongoDB: restores the users and roles of a backup of several databases (a packed folder). */
  restoreFolderUsers?: string;
  /** MongoDB: restores the dump's users and roles, keeping Serve's account. */
  restoreUsers?: string;
  /** Masked in any output. */
  password: string;
  /** InfluxDB's token, masked too. */
  token?: string;
  /** Database the service uses: plain SQL dumps from elsewhere are restored into it. */
  database: string;
  /** The account apps connect with: databases a restore creates are opened to it (MySQL, MariaDB). */
  username?: string;
  /** A database service's credentials (not a compose container's): restores under other names and of tables use them. */
  creds?: ReturnType<typeof databaseCreds>;
};

/**
 * What a backup reads from and writes to: a database service, or in a compose stack one of its
 * database containers (`db:<service>`), a volume (`volume:<name>`) or a host directory
 * (`dir:<path>`). Same retention and S3 handling for all of them.
 */
type Target = {
  label: string;
  /** Start of the backup file names. */
  stem: string;
  extension: string;
  s3DestinationId: string | null;
  retention: number;
  retentionS3: number;
  /** A copy stays on the server too; without it (a bucket only), it is removed once uploaded. */
  keepLocal: boolean;
  /** Backups are encrypted with it. */
  passphrase: string | null;
  /** More buckets each backup is copied to. */
  copies: string[];
  dump(file: string): Promise<number>;
  /** `onStopped`: the containers a storage restore stopped (empty once they run again). */
  restore(file: string, log: (line: string) => void, onStopped?: (ids: string[]) => Promise<void>, opts?: RestoreOptions): Promise<{ out: string; format: string; main?: string }>;
};

/**
 * The command for chosen databases; a backup with users (`withUsers`: a scheduled or manual backup,
 * not a copy between environments) takes that form for the main database too.
 */
function severalOf(cfg: NonNullable<ServiceRow["database"]>, creds: ReturnType<typeof databaseCreds>, databases?: string[] | null, withUsers = false) {
  const engine = engines[cfg.engine];
  if (!engine.backupDatabasesCommand) return null;
  const users = withUsers && !!cfg.backupUsers && ["postgres", "mysql", "mariadb"].includes(cfg.engine);
  const list = databases?.length ? databases : users ? [cfg.database ?? creds.database] : null;
  return list ? engine.backupDatabasesCommand(creds, list, users) : null;
}

/** databases: the ones a backup takes when they are more (or other) than the main one. */
async function databaseCommands(service: ServiceRow, databases?: string[] | null, withUsers = false): Promise<Commands> {
  const cfg = service.database;
  if (!cfg) throw new Error(`${service.name} is not a database`);
  const engine = engines[cfg.engine];
  const creds = databaseCreds(cfg, decrypt(cfg.password));
  const several = severalOf(cfg, creds, databases, withUsers);
  const { docker } = await serverOf(service);
  const q = (v: string) => `'${v.replace(/'/g, `'\\''`)}'`;
  return {
    docker,
    container: await databaseContainer(docker, service),
    engine: cfg.engine,
    backup: several ? several.command : engine.backupCommand(creds),
    restore: engine.restoreCommand(creds),
    restoreUsers: engine.restoreUsersCommand?.(creds),
    restoreFolderUsers: engine.restoreFolderUsersCommand?.(creds),
    restoreFolder: engine.restoreFolderCommand?.(creds),
    restorePlain:
      cfg.engine === "postgres"
        ? `PGPASSWORD=${q(creds.password)} psql -X -v ON_ERROR_STOP=1 -q -o /dev/null -U ${q(creds.username)} -d ${q(pgDbname(creds.database))}`
        : undefined,
    password: creds.password,
    token: creds.token,
    database: creds.database,
    username: creds.username,
    creds,
  };
}

/** Output of a short command in a container (reading a *_FILE secret). */
export async function execText(container: Docker.Container, docker: Docker, cmd: string[]) {
  const exec = await container.exec({ Cmd: cmd, AttachStdout: true, AttachStderr: true });
  const stream = await exec.start({ hijack: true, stdin: false });
  const out = new PassThrough();
  let text = "";
  out.on("data", (c: Buffer) => (text += c.toString()));
  docker.modem.demuxStream(stream, out, new PassThrough());
  await new Promise<void>((resolve) => stream.on("end", resolve));
  return (await execExitCode(exec)) === 0 ? text : null;
}

async function composeCommands(service: ServiceRow, name: string): Promise<Commands> {
  const { docker } = await serverOf(service);
  const [row] = await docker.listContainers({ filters: { label: [`${LABEL.service}=${service.id}`, `com.docker.compose.service=${name}`], status: ["running"] } });
  if (!row) throw new Error(`The ${name} container of ${service.name} is not running. Start the stack first.`);
  const container = docker.getContainer(row.Id);
  const info = await container.inspect();
  // Checked again on the container itself, not only through the list filter.
  if (info.Config.Labels?.[LABEL.service] !== service.id) throw new Error(`The ${name} container does not belong to ${service.name}.`);
  const engine = engineOfImage(info.Config.Image);
  if (!engine) throw new Error(`${name} runs ${info.Config.Image}, which is not a database that can be backed up.`);
  const env: Record<string, string> = {};
  for (const line of info.Config.Env ?? []) {
    const i = line.indexOf("=");
    if (i > 0) env[line.slice(0, i)] = line.slice(i + 1);
  }
  const files: Record<string, string> = {};
  for (const [k, v] of Object.entries(env))
    if (k.endsWith("_FILE") && v.startsWith("/")) {
      const text = await execText(container, docker, ["cat", v]).catch(() => null);
      if (text !== null) files[k] = text;
    }
  const creds = credsFromEnv(engine, env, files);
  if (typeof creds === "string") throw new Error(creds);
  // Redis and Valkey often get their password on the command line: redis-server --requirepass x.
  if ((engine === "redis" || engine === "valkey") && !creds.password) creds.password = requirePass([...(info.Config.Entrypoint ?? []), ...(info.Config.Cmd ?? [])]);
  // MongoDB in a stack: its users can be restored too, as for a database service.
  const restoreUsers = engine === "mongodb" && creds.username ? engines.mongodb.restoreUsersCommand?.({ ...creds, tlsRequired: false }) : undefined;
  const t: Commands = {
    docker,
    container,
    engine,
    ...dumpCommands(engine, creds),
    restoreUsers,
    password: creds.password,
    token: creds.token,
    database: creds.database ?? "",
    username: creds.username,
  };
  // ClickHouse in a stack keeps its data in databases the app names (Plausible: plausible), not
  // only in default: the backup takes every one. A listing that fails fails the backup.
  if (engine === "clickhouse") {
    const c = { username: creds.username, password: creds.password, database: creds.database || "default", tlsRequired: false };
    const spec = serverDatabases("clickhouse", c)!;
    const listed = (await runIn(t, `${spec.list} 2>/dev/null`, Readable.from([]), false))
      .split("\n")
      .map((l) => l.trim())
      .filter((l) => /^[A-Za-z0-9_][A-Za-z0-9_$-]{0,63}$/.test(l) && !spec.system.includes(l));
    const several = listed.length ? engines.clickhouse.backupDatabasesCommand?.(c, listed) : undefined;
    if (several) t.backup = several.command;
  }
  return t;
}

/**
 * Dumps through a database container into a file on this machine. The dump streams back. Returns the size.
 * `lowPriority` runs it under nice 19 (a priority, not a cap: Docker cannot limit the CPU of one command
 * in a running container); `timeoutMinutes` stops it, and every process it started, when it runs longer.
 */
async function dumpWith(t: Commands, file: string, opts: { timeoutMinutes?: number | null; lowPriority?: boolean } = {}) {
  const marker = `SERVE_EXEC=${crypto.randomBytes(8).toString("hex")}`;
  const q = (v: string) => `'${v.replace(/'/g, `'\\''`)}'`;
  // Images without nice (rare) dump at the usual priority.
  const command = opts.lowPriority ? `if command -v nice >/dev/null 2>&1; then exec nice -n 19 sh -c ${q(t.backup)}; else exec sh -c ${q(t.backup)}; fi` : t.backup;
  const exec = await t.container.exec({ Cmd: ["sh", "-c", command], AttachStdout: true, AttachStderr: true, Env: [marker] });
  const stream = await exec.start({ hijack: true, stdin: false });
  let timedOut = false;
  const stop = () => {
    timedOut = true;
    (stream as unknown as { destroy: (e?: Error) => void }).destroy(new Error("timeout"));
  };
  const timer = opts.timeoutMinutes ? setTimeout(stop, opts.timeoutMinutes * 60_000) : undefined;
  // The job past its own time limit stops it the same way.
  const signal = jobSignal();
  if (signal?.aborted) stop();
  else signal?.addEventListener("abort", stop, { once: true });
  const stdout = new PassThrough();
  const stderr = new PassThrough();
  let errText = "";
  stderr.on("data", (c: Buffer) => (errText += c.toString()));
  t.docker.modem.demuxStream(stream, stdout, stderr);
  stream.on("end", () => {
    stdout.end();
    stderr.end();
  });
  stream.on("error", (e: Error) => stdout.destroy(e));
  // MySQL, MariaDB and ClickHouse dump plain SQL: it is compressed here, on its way to the file
  // (the database images need no gzip). Others compress themselves or write binary formats.
  const compress = (t.engine === "mysql" || t.engine === "mariadb" || t.engine === "clickhouse") && file.endsWith(".gz");
  try {
    if (compress) await pipeline(stdout, zlib.createGzip({ level: 6 }), fs.createWriteStream(file));
    else await pipeline(stdout, fs.createWriteStream(file));
  } catch (e) {
    if (!timedOut) throw e;
  } finally {
    clearTimeout(timer);
    signal?.removeEventListener("abort", stop);
  }
  if (timedOut) {
    // Docker has no call to stop an exec: its processes are found by the marker and killed.
    const { killMarked } = await import("@/server/services/exec");
    await killMarked(t.container, marker);
    if (signal?.aborted) throw signal.reason;
    throw new Error(`The backup took longer than ${opts.timeoutMinutes} minutes and was stopped.`);
  }
  // The output ended; a large dump may still take a moment to exit.
  const exitCode = await execExitCode(exec, 60_000);
  const masked = maskSecrets(t, errText);
  if (exitCode !== 0) throw new Error(masked.trim() || (exitCode === null ? "The backup command did not finish" : `Backup command exited with ${exitCode}`));
  const { size } = await fs.promises.stat(file);
  if (size === 0) throw new Error(masked.trim() || "Backup produced an empty file");
  return size;
}

const maskSecrets = (t: Commands, text: string) => [t.password, t.token].reduce<string>((out, s) => (s ? out.replaceAll(s, "***") : out), text);

/** Output lines that say nothing about the restore. */
const NOISE = /Using a password on the command line interface can be insecure|^\s*$/;

/**
 * Run a shell command in a database container with `input` on stdin. Returns its output with the
 * password masked; `onOutput` also gets it as it comes, about once a second. `partial`: the command
 * may stop reading early (pg_restore -l reads only the table of contents).
 */
async function runIn(t: Commands, command: string, input: NodeJS.ReadableStream, gz: boolean, onOutput?: (text: string) => void, filter?: NodeJS.ReadWriteStream, partial = false) {
  const signal = jobSignal();
  signal?.throwIfAborted();
  const id = crypto.randomBytes(8).toString("hex");
  const marker = `SERVE_EXEC=${id}`;
  // Docker keeps the connection open, for up to a minute, when a command stops before it read all its
  // input. So the command says itself that it is done, and with which exit code. Errors go the same way
  // as the output (2>&1): on their own way they could arrive after that line, and be lost.
  const ended = new RegExp(`${id}:(\\d+)\\n`);
  const exec = await t.container.exec({
    Cmd: ["sh", "-c", `exec 2>&1\n(\n${command}\n)\nc=$?; printf '\\n%s\\n' "$SERVE_EXEC:$c"; exit $c`],
    AttachStdin: true,
    AttachStdout: true,
    AttachStderr: true,
    Env: [marker],
  });
  const stream = await exec.start({ hijack: true, stdin: true });
  // A job past its time limit: what it runs in the container stops too, so a restore started after it
  // never meets it still writing.
  let killed: Promise<void> | undefined;
  const stop = () => {
    killed = import("@/server/services/exec").then(({ killMarked }) => killMarked(t.container, marker));
    (stream as unknown as { destroy: () => void }).destroy();
  };
  signal?.addEventListener("abort", stop, { once: true });
  let ticker: NodeJS.Timeout | null = null;
  try {
    let output = "";
    let pending = "";
    let stopped = false;
    const mask = (text: string) => maskSecrets(t, text.replace(ended, ""));
    const flush = () => {
      const lines = pending.split("\n");
      pending = lines.pop() ?? "";
      const text = mask(`${lines.filter((l) => !NOISE.test(l)).join("\n")}\n`).trim();
      if (text) onOutput?.(text);
    };
    ticker = onOutput ? setInterval(flush, 1000) : null;
    const sink = new PassThrough();
    sink.on("data", (c: Buffer) => {
      // Only the end is kept: a restore that reports progress for hours would otherwise fill memory.
      output = (output + c.toString()).slice(-65536);
      if (onOutput) pending += c.toString();
      const code = ended.exec(output)?.[1];
      if (code && (partial || code !== "0")) {
        stopped = true;
        (stream as unknown as { destroy: () => void }).destroy();
      }
    });
    t.docker.modem.demuxStream(stream, sink, sink);
    const done = new Promise<void>((resolve) => {
      stream.on("end", resolve);
      stream.on("close", resolve);
    });
    // A file that cannot be read to the end (a corrupt gzip) fails the restore, even when the command accepted what it got.
    const stages: NodeJS.ReadWriteStream[] = [...(gz ? [zlib.createGunzip()] : []), ...(filter ? [filter] : [])];
    const readError = await pipeline([input, ...stages, stream as unknown as NodeJS.WritableStream], { end: false }).then(
      () => null,
      (e: Error) => e,
    );
    (stream as unknown as { end: () => void }).end();
    await done;
    if (signal?.aborted) {
      await killed;
      throw signal.reason;
    }
    const exitCode = await execExitCode(exec, 60_000);
    if (ticker) {
      clearInterval(ticker);
      pending += "\n";
      flush();
    }
    const clean = mask(output).trim();
    // Output already in the log: the error names its last line only.
    // The database's own ERROR line (and its DETAIL) says why; a HINT after it does not.
    const lines = clean.split("\n").filter((l) => l.trim());
    // ClickHouse says "Code: 62. DB::Exception: …", then lists every token it expected: only its reason is kept.
    // mongorestore says "<time>\tFailed: …", and a count of what it did restore after it.
    const errorAt = lines.findLastIndex((l) => /^(ERROR|FATAL)\b|^Code: \d+\. DB::Exception:/.test(l.replace(/^[^A-Z]*/, "")) || /^\S+\tFailed: /.test(l));
    const reason =
      errorAt >= 0
        ? lines
            .slice(errorAt, errorAt + 2)
            .filter((l, i) => i === 0 || /DETAIL/.test(l))
            .join(" ")
            .replace(/^\S+\t(?=Failed: )/, "")
            .replace(/\.? Expected one of:.*$/, ".")
        : null;
    const summary = onOutput ? (reason ?? lines.at(-1) ?? "") : clean.slice(-1500);
    if (exitCode !== null && exitCode !== 0) throw new Error(summary || `Command exited with ${exitCode}`);
    if (readError && !stopped) throw new Error(`Reading the file failed: ${readError.message}`);
    if (exitCode === null) throw new Error(clean.slice(-1500) || "The command did not finish");
    return clean;
  } finally {
    if (ticker) clearInterval(ticker);
    signal?.removeEventListener("abort", stop);
  }
}

/** Restores a dump into a database container; Redis and Valkey restart to load it. */
export async function restoreWith(
  t: Commands,
  file: string,
  log: (line: string) => void = () => {},
  opts: RestoreOptions = {},
): Promise<{ out: string; format: string; main?: string }> {
  if (opts.tables?.length) return restoreTables(t, file, log, opts);
  // Mongo archives are gzip streams already; everything else ending in .gz is unpacked on the way in.
  const gz = /\.gz$/i.test(file) && t.engine !== "mongodb";
  let { command, format } = await restoreCommandFor(t, file, gz);
  // The dump's unnamed database (a custom dump, or SQL without a database switch) under another
  // name: the restore connects to that one instead of the service's.
  const renamed = opts.renames?.[""];
  if (renamed && t.creds && t.engine !== "mongodb") {
    await ensureDatabase(t, renamed);
    if (format === "pg_dump custom format") command = engines.postgres.restoreCommand({ ...t.creds, database: renamed });
    else if (t.engine === "postgres") command = `${clientOf(t, renamed)} -o /dev/null`;
    else command = `MYSQL_PWD=${shq(t.password)} ${t.engine} -uroot ${shq(renamed)}`;
  }
  if (t.engine === "mongodb") command += mongoNamespaces(opts);
  log(`Format: ${format}${gz ? " (gzip)" : ""}`);
  const sql = format === "plain SQL" || t.engine === "mysql" || t.engine === "mariadb";
  const filter = sql ? await plainSqlFilter(t, file, gz, log, opts) : undefined;
  // What the backup writes into starts empty, and a whole backup empties the server: no database
  // or table of before is left over. The same for every engine that has databases.
  const spec = t.creds ? serverDatabases(t.engine, t.creds) : null;
  const sqlEngine = t.engine === "postgres" || t.engine === "mysql" || t.engine === "mariadb";
  const targets = filter ? filter.targets : t.engine === "mongodb" ? (opts.databases ?? []).map((d) => opts.renames?.[d] || d) : sqlEngine ? [renamed || t.database] : [];
  // What a failed restore changed, for putting it back: the databases it writes, or everything.
  let touched = false;
  const touch = () => {
    if (touched) return;
    touched = true;
    opts.onTouch?.(opts.whole || !targets.length ? null : targets);
  };
  let main: string | undefined;
  if (spec) {
    // Only plain names from the listing (its errors go nowhere): anything else is left alone.
    const listed = opts.whole
      ? (await runIn(t, `${spec.list} 2>/dev/null`, Readable.from([]), false))
          .split("\n")
          .map((l) => l.trim())
          .filter((l) => /^[A-Za-z0-9_][A-Za-z0-9_$-]{0,63}$/.test(l))
      : [];
    const empty = [...new Set([...targets, ...(opts.alsoEmpty ?? []), ...listed.filter((d) => !opts.keep?.includes(d))])].filter((d) => d && !spec.system.includes(d));
    // The backup has no database of the main one's name: its first one becomes the main one.
    if (opts.whole && sqlEngine && !targets.includes(t.database)) main = targets.find((d) => d && !spec.system.includes(d));
    touch();
    if (empty.length) log(`Emptying ${empty.join(", ")}: afterwards the server holds only what the backup holds`);
    for (const d of empty) await runIn(t, spec.drop(d), Readable.from([]), false);
    // The main database stays (empty) until the restore worked: a failed one leaves the service working.
    if (sqlEngine) for (const d of new Set([t.database, ...targets])) if (d && !spec.system.includes(d)) await ensureDatabase(t, d);
    // The restore connected to the main database, which is gone: it connects to the new one.
    if (main && format === "plain SQL" && t.engine === "postgres" && !renamed) command = `${clientOf(t, main)} -o /dev/null`;
    else if (main && t.engine !== "postgres" && !renamed) command = `MYSQL_PWD=${shq(t.password)} ${t.engine} -uroot ${shq(main)}`;
    // ClickHouse restores into its database by name: it must be there.
    if (t.engine === "clickhouse" && t.database && !spec.system.includes(t.database) && spec.create) await runIn(t, spec.create(t.database), Readable.from([]), false);
  }
  // The command's output goes to the log while it runs, so a long or failing restore can be followed.
  touch();
  const out = await runIn(t, command, fs.createReadStream(file), gz, log, filter);
  if (opts.users && (t.engine === "mysql" || t.engine === "mariadb")) {
    log("Restoring the dump's users and their rights; Serve's own accounts keep theirs");
    const q = (v: string) => `'${v.replace(/'/g, `'\\''`)}'`;
    await runIn(t, `export MYSQL_PWD=${q(t.password)}; ${t.engine} -uroot`, Readable.from([accountsMergeSql(protectedAccounts(t), opts.renames)]), false, log);
  }
  await recountRows(t, log);
  // A backup of chosen databases (a packed folder) has its users in admin's dump inside it.
  const users = /\.dir\.tar\.gz$/i.test(file) ? t.restoreFolderUsers : t.restoreUsers;
  if (opts.users && users) {
    log("Restoring the users of the dump; the account Serve connects with keeps its password");
    await runIn(t, users, fs.createReadStream(file), gz, log);
  }
  if (t.engine === "redis" || t.engine === "valkey") {
    log("Restarting to load the dump");
    await t.container.restart();
  }
  // The backup did not hold the main database: the old one goes now that its first one is in.
  if (main && spec && main !== t.database) await runIn(t, `${spec.drop(t.database)}`, Readable.from([]), false);
  return { out, format: `${format}${gz ? " (gzip)" : ""}`, main };
}

const shq = (v: string) => `'${v.replace(/'/g, `'\\''`)}'`;

/**
 * InnoDB keeps the row counts it saw while restored tables were empty (0) until enough rows change:
 * recount them, for the data explorer and for the query planner.
 */
async function recountRows(t: Commands, log: (line: string) => void) {
  if (t.engine !== "mysql" && t.engine !== "mariadb") return;
  const id = (col: string) => `'\`', REPLACE(${col}, '\`', '\`\`'), '\`'`;
  const list = `SELECT CONCAT('ANALYZE TABLE ', ${id("table_schema")}, '.', ${id("table_name")}, ';') FROM information_schema.tables WHERE table_type = 'BASE TABLE' AND table_schema NOT IN ('mysql', 'sys', 'information_schema', 'performance_schema')`;
  const client = `MYSQL_PWD=${shq(t.password)} ${t.engine} -uroot`;
  await runIn(t, `${client} -N -B -e ${shq(list)} | ${client} > /dev/null`, Readable.from([]), false).catch((e) => log(`Recounting rows failed: ${e.message}`));
}

/** A client in the database container, signed in as Serve: psql (to the postgres database) or mysql as root. */
function clientOf(t: Commands, database = "postgres") {
  if (t.engine === "postgres") return `PGPASSWORD=${shq(t.password)} psql -X -v ON_ERROR_STOP=1 -q -U ${shq(t.username ?? "postgres")} -d ${shq(pgDbname(database))}`;
  return `MYSQL_PWD=${shq(t.password)} ${t.engine} -uroot`;
}

/** Runs SQL in the database container as Serve. */
async function runSql(t: Commands, sqlText: string, database?: string) {
  await runIn(t, clientOf(t, database), Readable.from([`${sqlText}\n`]), false);
}

const pgIdent = (v: string) => `"${v.replaceAll('"', '""')}"`;
const myIdent = (v: string) => `\`${v.replaceAll("`", "``")}\``;

/** Creates a database when it is missing; on MySQL the account apps connect with gets it too. */
async function ensureDatabase(t: Commands, name: string) {
  if (t.engine === "postgres") {
    await runSql(
      t,
      `SELECT 'CREATE DATABASE ${pgIdent(name).replaceAll("'", "''")}' WHERE NOT EXISTS (SELECT FROM pg_database WHERE datname = '${name.replaceAll("'", "''")}')\\gexec`,
    );
    return;
  }
  const grant = t.username && t.username !== "root" ? ` GRANT ALL PRIVILEGES ON ${myIdent(name)}.* TO '${t.username.replaceAll("'", "''")}'@'%';` : "";
  await runSql(t, `CREATE DATABASE IF NOT EXISTS ${myIdent(name)};${grant}`);
}

async function dropDatabase(t: Commands, name: string) {
  await runSql(t, t.engine === "postgres" ? `DROP DATABASE IF EXISTS ${pgIdent(name)} WITH (FORCE);` : `DROP DATABASE IF EXISTS ${myIdent(name)};`).catch(() => {});
}

/** mongorestore flags for chosen databases and new names (its namespaces are database.collection). */
function mongoNamespaces(opts: RestoreOptions) {
  const flags: string[] = [];
  for (const d of opts.databases ?? []) if (d) flags.push(`--nsInclude=${shq(`${d}.*`)}`);
  for (const [from, to] of Object.entries(opts.renames ?? {})) if (from && to && from !== to) flags.push(`--nsFrom=${shq(`${from}.*`)}`, `--nsTo=${shq(`${to}.*`)}`);
  return flags.length ? ` ${flags.join(" ")}` : "";
}

/**
 * Only some tables: the chosen database goes into a temporary database first, then the tables are
 * copied from there with the engine's own dump tool (indexes, keys and their data together), and
 * the temporary database is dropped. Tables of the same name are replaced; others stay as they are.
 */
async function restoreTables(t: Commands, file: string, log: (line: string) => void, opts: RestoreOptions): Promise<{ out: string; format: string }> {
  if (t.engine !== "postgres" && t.engine !== "mysql" && t.engine !== "mariadb") throw new Error("Restoring single tables works for Postgres, MySQL and MariaDB.");
  const tables = opts.tables ?? [];
  const src = opts.databases?.[0] ?? "";
  const final = opts.renames?.[src] || (opts.keepNames && src ? src : t.database);
  const tmp = `serve_restore_${crypto.randomBytes(4).toString("hex")}`;
  log(`Restoring ${tables.length === 1 ? "1 table" : `${tables.length} tables`} into ${final}: ${tables.join(", ")}`);
  try {
    const { format } = await restoreWith(t, file, log, {
      ...opts,
      tables: undefined,
      whole: undefined,
      onTouch: undefined,
      users: false,
      keepNames: true,
      databases: src ? [src] : undefined,
      renames: { [src]: tmp },
    });
    await ensureDatabase(t, final);
    log(`Copying the tables into ${final}`);
    opts.onTouch?.([final]);
    if (t.engine === "postgres") {
      const pgDump = `PGPASSWORD=${shq(t.password)} pg_dump -U ${shq(t.username ?? "postgres")} -d ${shq(pgDbname(tmp))} --clean --if-exists --no-owner --no-privileges ${tables.map((x) => `-t ${shq(x)}`).join(" ")}`;
      await runIn(t, `(set -o pipefail) 2>/dev/null && set -o pipefail; ${pgDump} | ${clientOf(t, final)}`, Readable.from([]), false, log);
    } else {
      const dump = t.engine === "mariadb" ? "$(command -v mariadb-dump || echo mysqldump)" : "mysqldump";
      await runIn(
        t,
        `(set -o pipefail) 2>/dev/null && set -o pipefail; export MYSQL_PWD=${shq(t.password)}; ${dump} -uroot --single-transaction${t.engine === "mysql" ? " --set-gtid-purged=OFF" : ""} ${shq(tmp)} ${tables.map(shq).join(" ")} | ${t.engine} -uroot ${shq(final)}`,
        Readable.from([]),
        false,
        log,
      );
    }
    await recountRows(t, log);
    return { out: "", format };
  } finally {
    await dropDatabase(t, tmp);
  }
}

/** Dump a database service into a file on this machine. Returns the size. */
/**
 * Dumps a database container Serve does not manage (one being copied into a project), with the
 * same commands as a backup. `databases`: every database of it, where the engine takes several.
 */
export async function dumpOutsideDatabase(
  docker: Docker,
  containerId: string,
  engine: DatabaseConfig["engine"],
  creds: { username: string; password: string; database: string },
  databases: string[] | null,
  file: string,
) {
  const e = engines[engine];
  const c = { ...creds, tlsRequired: false };
  const several = databases?.length && e.backupDatabasesCommand ? e.backupDatabasesCommand(c, databases) : null;
  const t = {
    docker,
    container: docker.getContainer(containerId),
    engine,
    backup: several ? several.command : e.backupCommand(c),
    restore: "",
    password: creds.password,
    database: creds.database,
  } satisfies Commands;
  return { size: await dumpWith(t, file), extension: several ? several.extension : e.backupExtension };
}

export async function dumpDatabase(service: ServiceRow, file: string) {
  return dumpWith(await databaseCommands(service), file);
}

/** Run a shell command in a database container with `input` on stdin. Returns its output with the password masked. */
export async function runWithInput(service: ServiceRow, command: string, input: NodeJS.ReadableStream, gz: boolean, password: string) {
  return runIn({ ...(await databaseCommands(service)), password }, command, input, gz);
}

/** Restore a dump file (made by dumpDatabase for the same engine) into a database service. */
export async function restoreDumpFile(service: ServiceRow, file: string) {
  return (await restoreWith(await databaseCommands(service), file)).out;
}

const fileSafe = (s: string) =>
  s
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(-40) || "data";

/** Short hash of a backup key: names that squash to the same text still get their own files. */
const keyHash = (key: string) => crypto.createHash("sha256").update(key).digest("hex").slice(0, 6);

/** The target of a backup row: a compose key when it has one, else the database service. */
export async function targetOf(service: ServiceRow, key: string | null, databases?: string[] | null): Promise<Target> {
  if (!key) {
    const cfg = service.database;
    if (!cfg) throw new Error(`${service.name} is not a database`);
    const engine = engines[cfg.engine];
    const several = severalOf(cfg, databaseCreds(cfg, ""), databases, true);
    return {
      label: service.name,
      stem: service.slug,
      extension: several ? several.extension : engine.backupExtension,
      s3DestinationId: cfg.s3DestinationId ?? null,
      retention: cfg.backupRetention,
      retentionS3: cfg.backupRetentionS3 ?? cfg.backupRetention,
      keepLocal: !cfg.s3DestinationId || cfg.backupLocal !== false,
      passphrase: cfg.backupPassphrase ? decrypt(cfg.backupPassphrase) : null,
      copies: (cfg.backupCopyDestinationIds ?? []).filter((id) => id !== cfg.s3DestinationId),
      dump: async (file) => dumpWith(await databaseCommands(service, databases, true), file, { timeoutMinutes: cfg.backupTimeoutMinutes, lowPriority: cfg.backupLowPriority }),
      restore: async (file, log, _onStopped, opts) => restoreWith(await databaseCommands(service), file, log, opts),
    };
  }
  const parsed = parseBackupKey(key);
  if (!parsed || (service.type !== "compose" && service.type !== "app")) throw new Error("This backup does not belong to this service.");
  if (parsed.kind === "db" && service.type !== "compose") throw new Error("Database backups of containers are for compose stacks.");
  const cfg = service.composeBackups?.[key];
  const base = {
    s3DestinationId: cfg?.s3DestinationId ?? null,
    retention: cfg?.retention ?? 7,
    retentionS3: cfg?.retentionS3 ?? cfg?.retention ?? 7,
    keepLocal: !cfg?.s3DestinationId || cfg.local !== false,
    passphrase: cfg?.passphrase ? decrypt(cfg.passphrase) : null,
    copies: (cfg?.copyDestinationIds ?? []).filter((id) => id !== cfg?.s3DestinationId),
  };
  if (parsed.kind === "db") {
    const commands = await composeCommands(service, parsed.name);
    return {
      ...base,
      label: `${service.name} / ${parsed.name}`,
      stem: `${service.slug}-${fileSafe(parsed.name)}-${keyHash(key)}`,
      extension: DUMP_EXTENSION[commands.engine],
      dump: (file) => dumpWith(commands, file, { timeoutMinutes: cfg?.timeoutMinutes, lowPriority: cfg?.lowPriority }),
      restore: (file, log, _onStopped, opts) => restoreWith(commands, file, log, opts),
    };
  }
  // Storage: only a volume or directory the stack's own containers mount.
  const server = await serverOf(service);
  const { docker } = server;
  const source = { kind: parsed.kind, source: parsed.name };
  const mounted = (await stackStorage(server, service.id)).some((m) => m.kind === source.kind && m.source === source.source);
  if (!mounted) throw new Error(`${parsed.name} is not mounted by ${service.name} any more.`);
  return {
    ...base,
    label: `${service.name} / ${parsed.name}`,
    stem: `${service.slug}-${fileSafe(parsed.name)}-${keyHash(key)}`,
    extension: "tar.gz",
    dump: (file) => dumpStorage(docker, source, file),
    restore: async (file, log, onStopped) => ({ out: await restoreStorage(docker, service.id, source, file, log, onStopped), format: "tar.gz" }),
  };
}

/**
 * The databases a backup takes now: null for the engine's usual backup (the main database;
 * every database on MongoDB). Chosen ones the server no longer has are left out, with a line
 * in the log; none left takes the usual backup.
 */
/**
 * The databases of a database service a backup can take: its main database and the others on the
 * server (PostgreSQL's "postgres" included), without the copies made for branches (those go with
 * the branch's own backups).
 */
/** The databases of a service's branches (on the same server): a restore leaves them be. */
async function branchDatabases(serviceId: string) {
  const rows = await db
    .select({ database: schema.databaseBranch.database, extra: schema.databaseBranch.extraDatabases, name: schema.databaseBranch.name })
    .from(schema.databaseBranch)
    .where(eq(schema.databaseBranch.serviceId, serviceId));
  const { copyDatabaseName } = await import("@/server/databases/branches");
  return rows.flatMap((b) => [b.database, ...b.extra.map((d) => copyDatabaseName(d, b.name))]);
}

export async function backupableDatabases(service: ServiceRow): Promise<string[] | null> {
  const cfg = service.database;
  if (!cfg) return null;
  const { listDatabases } = await import("@/server/databases/list");
  const found = await listDatabases(service).catch(() => null);
  if (!found) return null;
  const branchRows = await db
    .select({ database: schema.databaseBranch.database, extra: schema.databaseBranch.extraDatabases, name: schema.databaseBranch.name })
    .from(schema.databaseBranch)
    .where(eq(schema.databaseBranch.serviceId, service.id));
  const { copyDatabaseName } = await import("@/server/databases/branches");
  const copies = new Set(branchRows.flatMap((b) => [b.database, ...b.extra.map((d) => copyDatabaseName(d, b.name))]));
  // PostgreSQL's own "postgres" database is often used for data too: it is offered like the others.
  const own = cfg.engine === "postgres" ? ["postgres"] : [];
  return [...new Set([cfg.database, ...found, ...own])].filter((d) => d && !copies.has(d)).sort();
}

async function backupDatabasesNow(service: ServiceRow, asked: string[] | null, log: (line: string) => Promise<void>) {
  const cfg = service.database;
  if (!cfg || !asked?.length || !engines[cfg.engine].backupDatabasesCommand) return null;
  // Every database: the ones on the server at the time of the backup, new ones included.
  let chosen = asked;
  // MongoDB's usual backup already takes every database, in one archive.
  const { all: every, skip } = readChoice(asked);
  // MongoDB's usual backup takes every database in one archive; with some left out it goes one by one.
  if (every && !skip.length && cfg.engine === "mongodb") return null;
  if (every) {
    const all = await backupableDatabases(service);
    if (!all) {
      await log("Could not list the databases of the server: backing up the main database only.");
      return null;
    }
    chosen = all.filter((d) => !skip.includes(d));
    if (skip.length) await log(`Leaving out ${skip.join(", ")}.`);
    if (!chosen.length) {
      await log("Every database is left out: backing up the main database.");
      return null;
    }
  }
  // Only the main database: the usual backup (and file format) is that.
  if (chosen.length === 1 && chosen[0] === cfg.database && cfg.engine !== "mongodb") return null;
  const { listDatabases } = await import("@/server/databases/list");
  const found = await listDatabases(service).catch(() => null);
  if (!found) return chosen;
  const kept = chosen.filter((d) => found.includes(d) || (d === cfg.database && cfg.engine !== "mongodb") || (d === "postgres" && cfg.engine === "postgres"));
  for (const d of chosen.filter((x) => !kept.includes(x))) await log(`Left out ${d}: the server has no database by that name any more.`);
  return kept.length ? kept : null;
}

/** Takes a backup. `protect` is a backup retention must keep (the one a safety backup precedes). */
/** SHA-256 of a file, read as a stream. */
export async function fileSha256(file: string) {
  const hash = crypto.createHash("sha256");
  await pipeline(fs.createReadStream(file), hash);
  return hash.digest("hex");
}

/** Fails when the file is not the one the backup wrote (damaged on disk, or in the bucket). Older backups have no checksum. */
export async function checkIntegrity(backup: { id: string; checksum: string | null }, file: string) {
  if (!backup.checksum) return;
  const now = await fileSha256(file);
  if (now !== backup.checksum) throw new Error("The backup file is damaged: its checksum does not match the one recorded when it was made. Nothing was restored.");
  await logLine(backup.id, "Checksum verified");
}

export async function runBackup(backupId: string, protect?: string, choice?: BackupChoice) {
  const backup = await db.query.backup.findFirst({
    where: eq(schema.backup.id, backupId),
    with: { service: true },
  });
  if (!backup) return;
  const saved = backup.service;
  // Back up now with other settings: this backup only. Retention keeps following the saved ones.
  const cfg = saved.database;
  const service =
    choice && cfg && !backup.target
      ? {
          ...saved,
          database: {
            ...cfg,
            s3DestinationId: choice.s3DestinationId !== undefined ? choice.s3DestinationId : cfg.s3DestinationId,
            backupCopyDestinationIds: choice.copies ?? cfg.backupCopyDestinationIds,
            backupLocal: choice.local ?? cfg.backupLocal,
            backupUsers: choice.users ?? cfg.backupUsers,
            backupPassphrase: choice.encrypt === false ? null : cfg.backupPassphrase,
          },
        }
      : saved;
  if (!backup.target && !service.database) return;
  const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
  let file: string | null = null;
  let label = service.name;

  try {
    // The databases asked for (this backup's, else the service's choice), those still there.
    const databases = backup.target ? null : await backupDatabasesNow(service, backup.databases ?? service.database?.backupDatabases ?? null, (l) => logLine(backup.id, l));
    const t = await targetOf(service, backup.target, databases);
    label = t.label;
    // What it takes, not what was asked: chosen databases the server no longer has are not in it,
    // and with none left it is the usual backup of the main database (null).
    if (!backup.target && (databases || backup.databases)) await db.update(schema.backup).set({ databases }).where(eq(schema.backup.id, backup.id));
    // The backup's own id at the end: two backups started in the same second (two apps deploying,
    // each backing the database up first) never share a file.
    let filename = `${t.stem}-${stamp}-${backup.id.slice(-6)}.${t.extension}`;
    file = backupFile(service.id, filename);
    // Known before the dump starts, so a restart mid-way can remove the partial file.
    await db.update(schema.backup).set({ filename }).where(eq(schema.backup.id, backup.id));
    await fs.promises.mkdir(path.dirname(file), { recursive: true });
    let size = await t.dump(file);
    let hint: string | null = null;
    if (t.passphrase) {
      // Encrypted before it is stored or uploaded; the plain dump never stays on disk.
      const plain = file;
      file = `${plain}${ENCRYPTED_SUFFIX}`;
      filename = `${filename}${ENCRYPTED_SUFFIX}`;
      await db.update(schema.backup).set({ filename }).where(eq(schema.backup.id, backup.id));
      try {
        await encryptFile(plain, file, t.passphrase);
      } finally {
        await fs.promises.rm(plain, { force: true });
      }
      size = (await fs.promises.stat(file)).size;
      hint = keyHint(t.passphrase);
      await logLine(backup.id, "Encrypted with the backup passphrase");
    }
    const checksum = await fileSha256(file);

    await logLine(backup.id, `Dumped ${filename} (${size} bytes, SHA-256 ${checksum.slice(0, 12)})`);

    // A failed upload keeps the local copy; the backup still counts.
    const s3 = await s3For(t.s3DestinationId);
    let s3Status: "uploaded" | "failed" | null = null;
    const failedBuckets: string[] = [];
    if (s3) {
      try {
        await s3Upload(s3, s3Key(s3.prefix, service.slug, filename), file);
        s3Status = "uploaded";
        await logLine(backup.id, `Uploaded to ${storageLabel(s3)}`);
      } catch (e) {
        s3Status = "failed";
        failedBuckets.push(s3.bucket);
        await logLine(backup.id, `Upload to ${storageLabel(s3)} failed: ${(e as Error).message}`);
      }
    }

    // More copies, each in its own bucket. One that fails is noted; the backup still counts.
    const copies: { destinationId: string; status: "uploaded" | "failed" }[] = [];
    for (const id of t.copies) {
      const extra = await s3For(id).catch(() => null);
      if (!extra) continue;
      try {
        await s3Upload(extra, s3Key(extra.prefix, service.slug, filename), file);
        copies.push({ destinationId: id, status: "uploaded" });
        await logLine(backup.id, `Copied to ${storageLabel(extra)}`);
      } catch (e) {
        copies.push({ destinationId: id, status: "failed" });
        failedBuckets.push(extra.bucket);
        await logLine(backup.id, `Copy to ${storageLabel(extra)} failed: ${(e as Error).message}`);
      }
    }

    await db
      .update(schema.backup)
      .set({
        status: "success",
        filename,
        size,
        checksum,
        keyHint: hint,
        copies: copies.length ? copies : null,
        destination: s3Status === "uploaded" ? s3!.id : "local",
        s3Status,
        finishedAt: new Date(),
      })
      .where(eq(schema.backup.id, backup.id));
    // The backup is done: a failing cleanup of older ones must not undo it.
    // Chosen for this backup only: in the bucket only, its file leaves the server once uploaded.
    if (service !== saved && !t.keepLocal && s3Status === "uploaded") await fs.promises.rm(file, { force: true });
    const kept = service === saved ? t : await targetOf(saved, null, databases);
    await applyRetention(service.id, backup.target, kept.keepLocal ? kept.retention : 0, kept.retentionS3, protect, backup.id).catch((e) =>
      logLine(backup.id, `Removing old backups failed: ${(e as Error).message}`).catch(() => {}),
    );
    // The backup is there, but not everywhere it should be: a bucket-only setup may have no copy off the server.
    if (failedBuckets.length) {
      void notify(await orgOfService(service.id), "backup.failed", {
        ok: false,
        title: `Backup of ${label} was not uploaded to ${failedBuckets.join(", ")}`,
        body: `${filename} is on the server; see its log for the error.`,
        url: `/projects/${service.projectId}/services/${service.id}/backups`,
        serviceId: service.id,
        dedupKey: `backup-upload:${service.id}:${backup.target ?? ""}`,
        data: { backupId: backup.id, filename, buckets: failedBuckets },
      });
    } else if (backup.trigger === "schedule") {
      void notify(await orgOfService(service.id), "backup.success", {
        ok: true,
        title: `Backup of ${label} finished`,
        body: filename,
        url: `/projects/${service.projectId}/services/${service.id}/backups`,
        serviceId: service.id,
        dedupKey: `backup:${service.id}:${backup.target ?? ""}`,
        data: { backupId: backup.id, filename, size, s3: s3Status },
      });
    }
  } catch (error) {
    if (file) await fs.promises.rm(file, { force: true });
    const message = error instanceof Error ? error.message : String(error);
    await db
      .update(schema.backup)
      .set({ status: "failed", error: message.slice(0, 2000), finishedAt: new Date(), filename: null })
      .where(eq(schema.backup.id, backup.id));
    void notify(await orgOfService(service.id), "backup.failed", {
      ok: false,
      title: `Backup of ${label} failed`,
      body: message.slice(0, 400),
      url: `/projects/${service.projectId}/services/${service.id}/backups`,
      error: message.slice(0, 2000),
      serviceId: service.id,
      dedupKey: `backup:${service.id}:${backup.target ?? ""}`,
      data: { backupId: backup.id },
    });
    throw error;
  }
}

/**
 * Keeps the newest `keepLocal` backups on this machine and `keepS3` in S3. A backup
 * whose copies are all gone is removed from the list. Imported files are kept.
 */
/** keepLocal 0: copies live in the bucket only, so each one uploaded loses its file on the server (one that failed to upload keeps it). */
/** A backup's S3 copies: its main bucket (destination) and the more buckets it was copied to. */
function s3Copies(b: typeof schema.backup.$inferSelect) {
  return [...(b.destination !== "local" ? [b.destination] : []), ...(b.copies ?? []).filter((c) => c.status === "uploaded").map((c) => c.destinationId)];
}

async function deleteS3Copies(b: typeof schema.backup.$inferSelect, slug: string) {
  let ok = true;
  for (const id of s3Copies(b)) {
    const s3 = await s3For(id).catch(() => null);
    if (s3)
      ok =
        (await s3Delete(s3, s3Key(s3.prefix, slug, b.filename!)).then(
          () => true,
          () => false,
        )) && ok;
  }
  return ok;
}

/**
 * Removes old backups: the newest `keepLocal` stay on the server and the newest `keepS3` in the
 * buckets.
 */
/** `self`: the backup that was just made, kept whatever its date (a safety backup may carry an older one). */
async function applyRetention(serviceId: string, target: string | null, keepLocal: number, keepS3: number, protect?: string, self?: string) {
  const rows = await db
    .select()
    .from(schema.backup)
    .where(and(eq(schema.backup.serviceId, serviceId), eq(schema.backup.status, "success"), target ? eq(schema.backup.target, target) : isNull(schema.backup.target)))
    .orderBy(desc(schema.backup.createdAt));
  // A backup queued for a restore (marked running when queued) waits for it, after this job.
  // Safety backups taken before a restore or import stay until someone deletes them: after a
  // restore that went wrong, one can be the only copy of the data as it was.
  const cleanable = rows.filter((b) => b.trigger !== "import" && b.trigger !== "pre-import" && b.id !== protect && b.id !== self && b.restoreStatus !== "running");
  const [svc] = await db.select({ slug: schema.service.slug }).from(schema.service).where(eq(schema.service.id, serviceId));
  // Each kind counts on its own: backups before deploys (an app deploying often never pushes out the
  // scheduled ones), and backups of some databases only (a few of those never push out the full ones).
  const groups = new Map<string, typeof cleanable>();
  for (const b of cleanable) {
    const key = `${b.trigger === "pre-deploy" ? "pre-deploy" : "other"}|${b.databases ? JSON.stringify([...b.databases].sort()) : "main"}`;
    groups.set(key, [...(groups.get(key) ?? []), b]);
  }
  for (const group of groups.values()) await cleanGroup(group, serviceId, svc?.slug, keepLocal, keepS3);
}

async function cleanGroup(own: (typeof schema.backup.$inferSelect)[], serviceId: string, slug: string | undefined, keepLocal: number, keepS3: number) {
  const svc = slug ? { slug } : null;
  const inBucket = own.filter((b) => s3Copies(b).length > 0);
  // The newest of each list (never fewer than one).
  const newest = (list: { id: string }[], n: number) => new Set(list.slice(0, Math.max(1, n)).map((b) => b.id));
  const keepRemote = newest(inBucket, keepS3);
  const keepHere = newest(own, keepLocal);
  // The newest backup that passed its restore test stays too: newer ones could all be broken.
  const proven = own.find((b) => b.verifyStatus === "passed");
  if (proven) {
    keepHere.add(proven.id);
    if (s3Copies(proven).length) keepRemote.add(proven.id);
  }
  for (const b of own) {
    if (!b.filename) continue;
    const inS3 = s3Copies(b).length > 0;
    const dropLocal = keepLocal === 0 ? inS3 : !keepHere.has(b.id);
    let dropS3 = inS3 && !keepRemote.has(b.id);
    if (dropLocal) await fs.promises.rm(backupFile(serviceId, b.filename), { force: true });
    if (dropS3 && svc) {
      // A failed delete keeps the copies listed, so the next run tries again.
      dropS3 = await deleteS3Copies(b, svc.slug);
      if (dropS3) await db.update(schema.backup).set({ s3Status: "deleted", destination: "local", copies: null }).where(eq(schema.backup.id, b.id));
    }
    if (dropLocal && (!inS3 || dropS3)) await db.delete(schema.backup).where(eq(schema.backup.id, b.id));
  }
}

/** Whether the backup file is still on this machine. */
export function hasLocalCopy(b: { serviceId: string; filename: string | null }) {
  return !!b.filename && fs.existsSync(backupFile(b.serviceId, b.filename));
}

/** Streams a backup stored only in S3. */
export async function openS3Backup(b: typeof schema.backup.$inferSelect) {
  if (!b.filename) return null;
  const [svc] = await db.select({ slug: schema.service.slug }).from(schema.service).where(eq(schema.service.id, b.serviceId));
  if (!svc) return null;
  // The main bucket first, then the copies: one bucket being down does not lose the backup.
  for (const id of s3Copies(b)) {
    const s3 = await s3For(id).catch(() => null);
    const stream = s3 ? await s3Stream(s3, s3Key(s3.prefix, svc.slug, b.filename)).catch(() => null) : null;
    if (stream) return stream;
  }
  return null;
}

/**
 * Removes a backup's file and its S3 copy. Only `destination` says where a copy is: a local backup
 * (an import, a failed upload, a copy retention removed) has none, and an object of the same name
 * in the service's bucket is not its own. `_s3Id` (the service's destination) is not used.
 */
export async function deleteBackupFiles(b: typeof schema.backup.$inferSelect, _s3Id?: string | null) {
  if (!b.filename) return;
  await fs.promises.rm(backupFile(b.serviceId, b.filename), { force: true });
  const [svc] = await db.select({ slug: schema.service.slug }).from(schema.service).where(eq(schema.service.id, b.serviceId));
  if (svc) await deleteS3Copies(b, svc.slug);
}

/**
 * Cleans a plain SQL dump on its way in (see sql-filter.ts): reads it once to find its databases,
 * then leaves out users, roles and system databases. Says in the log what it changed.
 */
/** Accounts a restore never changes: the one Serve connects with, and the engine's superuser. */
/**
 * Accounts a restore never changes: the one Serve connects with, the server's superuser, and the
 * logins of Serve's connection pooler and read replicas (their passwords are this server's own).
 */
const protectedAccounts = (t: Commands) => [...new Set([t.username, t.engine === "postgres" ? "postgres" : "root", POOLER_ROLE, REPLICATION_USER].filter((u): u is string => !!u))];

async function plainSqlFilter(t: Commands, file: string, gz: boolean, log: (line: string) => void, opts: RestoreOptions) {
  const keepNames = !!opts.keepNames;
  const engine = t.engine as SqlEngine;
  const src = fs.createReadStream(file);
  const lines = readline.createInterface({ input: gz ? src.pipe(zlib.createGunzip()) : src, crlfDelay: Number.POSITIVE_INFINITY });
  const plan = await planSql(engine, lines).finally(() => src.destroy());
  const filter = sqlLineFilter(engine, plan, t.database, {
    keepNames,
    user: t.username,
    users: opts.users,
    protect: protectedAccounts(t),
    only: opts.databases,
    renames: opts.renames,
  });
  const named = plan.databases.filter((d) => d !== "");
  log(
    named.length > 1 || (keepNames && named.length === 1)
      ? `The dump holds ${named.length === 1 ? "the database" : `${named.length} databases`} (${named.join(", ")}); each is restored as a database of its own.`
      : named[0] && named[0] !== t.database
        ? `Restoring the dump's database ${named[0]} into ${t.database}.`
        : `Restoring into ${t.database || "the database"}.`,
  );
  // The data lands in databases of the dump's own names, none of them the one the connection URL names.
  const landed = named.filter((d) => !opts.databases?.length || opts.databases.includes(d)).map((d) => opts.renames?.[d] || d);
  if (keepNames && landed.length && !plan.databases.includes("") && !landed.includes(t.database) && !landed.some((d) => d.startsWith("serve_restore_")))
    log(`The connection URL names ${t.database}, which this dump does not fill. To connect to ${landed[0]} instead, open Settings → Credentials and choose Use another.`);
  log(
    opts.users
      ? "The dump's users, roles and rights are restored too, except Serve's own accounts, which stay as they are."
      : "Users, passwords, grants and system databases of the dump are left out, so the account Serve connects with stays as it is.",
  );
  return Object.assign(sqlFilterStream(filter), { targets: filter.targets });
}

/** First bytes of a backup (after gunzip for .gz files), to tell dump formats apart. */
async function peek(file: string, gz: boolean, bytes = 8): Promise<Buffer> {
  const src = fs.createReadStream(file);
  const stream = gz ? src.pipe(zlib.createGunzip()) : src;
  try {
    for await (const chunk of stream) return (chunk as Buffer).subarray(0, bytes);
    return Buffer.alloc(0);
  } catch {
    return Buffer.alloc(0);
  } finally {
    src.destroy();
  }
}

/** The command that restores this file: pg_restore for custom dumps, psql for plain SQL. */
const SYSTEM_DATABASES = new Set(["mysql", "sys", "information_schema", "performance_schema", "postgres", "template0", "template1", "admin", "local", "config"]);
/** A database name a restore may create or write into: letters, digits, _ $ and -, not the engines' own. */
export const restoreName = (name: string) => /^[A-Za-z0-9_][A-Za-z0-9_$-]{0,62}$/.test(name) && !SYSTEM_DATABASES.has(name);

/**
 * Why a SQL dump cannot go into this engine (a MySQL dump into Postgres, or the other way), from its
 * first bytes; null when it may. MySQL and MariaDB read each other's dumps.
 */
export async function wrongEngine(engine: string, file: string, gz: boolean): Promise<string | null> {
  if (engine !== "postgres" && engine !== "mysql" && engine !== "mariadb") return null;
  const head = (await peek(file, gz, 4096).catch(() => Buffer.alloc(0))).toString("latin1");
  const mysql = /^-- (MySQL|MariaDB) dump|^\/\*!\d{5} SET /m.test(head);
  const postgres = head.startsWith("PGDMP") || /^-- PostgreSQL database (cluster )?dump/m.test(head);
  if (engine === "postgres" && mysql) return "This is a MySQL or MariaDB dump, and this database is PostgreSQL. Import it into a MySQL or MariaDB database.";
  if (engine !== "postgres" && postgres)
    return `This is a PostgreSQL dump, and this database is ${engine === "mysql" ? "MySQL" : "MariaDB"}. Import it into a PostgreSQL database.`;
  return null;
}

async function restoreCommandFor(t: Commands, file: string, gz: boolean) {
  const wrong = await wrongEngine(t.engine, file, gz);
  if (wrong) throw new Error(wrong);
  if (t.restoreFolder && /\.dir\.tar\.gz$/i.test(file)) return { command: t.restoreFolder, format: "dumps of several databases" };
  if (t.engine === "postgres" && t.restorePlain) {
    const head = await peek(file, gz, 5);
    if (head.toString("latin1") !== "PGDMP") return { command: t.restorePlain, format: "plain SQL" };
    return { command: t.restore, format: "pg_dump custom format" };
  }
  return { command: t.restore, format: DUMP_EXTENSION[t.engine] };
}

/** Another database service to restore into: same organization and engine. */
async function intoService(source: ServiceRow, id: string) {
  const [row] = await db
    .select({ service: schema.service, org: schema.project.organizationId })
    .from(schema.service)
    .innerJoin(schema.project, eq(schema.service.projectId, schema.project.id))
    .where(eq(schema.service.id, id));
  const [from] = await db.select({ org: schema.project.organizationId }).from(schema.project).where(eq(schema.project.id, source.projectId));
  if (!row || row.org !== from?.org || row.service.type !== "database" || row.service.database?.engine !== source.database?.engine)
    throw new Error("Restore into a database service of the same kind in this organization.");
  return row.service;
}

/** The backup's file on this machine, downloaded from S3 when only the copy there is left. */
export async function localBackupFile(backup: typeof schema.backup.$inferSelect & { service: ServiceRow }) {
  const file = backupFile(backup.serviceId, backup.filename!);
  if (!fs.existsSync(file)) {
    await fs.promises.mkdir(path.dirname(file), { recursive: true });
    let done = false;
    // The main bucket first, then the copies.
    for (const id of s3Copies(backup)) {
      const s3 = await s3For(id).catch(() => null);
      if (!s3) continue;
      await logLine(backup.id, `Downloading from ${storageLabel(s3)}`);
      done = await s3Download(s3, s3Key(s3.prefix, backup.service.slug, backup.filename!), file).then(
        () => true,
        (e: Error) => (void logLine(backup.id, `Download failed: ${e.message}`), false),
      );
      if (done) break;
    }
    if (!done) throw new Error("The backup file is missing.");
  }
  return file;
}

export type BackupContents = {
  /** name: as the dump calls it ("" for its unnamed database); label: what to show. */
  databases: { name: string; label: string; tables: string[] }[];
  /** Whether tables can be chosen (Postgres, MySQL, MariaDB). */
  tables: boolean;
};

const contentsCache = new Map<string, BackupContents>();

/**
 * The databases and tables inside a database backup, for choosing what to restore. SQL dumps are
 * read once; a Postgres custom dump is listed by pg_restore in the database's container. Empty
 * when nothing can be chosen (Redis, Valkey, ClickHouse, compose targets, MongoDB without a list).
 */
export async function backupContents(backupId: string, passphrase?: string | null): Promise<BackupContents> {
  const hit = contentsCache.get(backupId);
  if (hit) return hit;
  const backup = await db.query.backup.findFirst({ where: eq(schema.backup.id, backupId), with: { service: true } });
  const cfg = backup?.service.database;
  if (!backup?.filename || backup.target || !cfg) return { databases: [], tables: false };
  const main = cfg.database ?? "";
  let result: BackupContents = { databases: [], tables: false };
  if (cfg.engine === "mongodb") {
    result = { databases: (backup.databases ?? []).filter((d) => d !== "*" && !d.startsWith("!")).map((d) => ({ name: d, label: d, tables: [] })), tables: false };
  } else if (cfg.engine === "postgres" || cfg.engine === "mysql" || cfg.engine === "mariadb") {
    // Read only once it is the file the backup wrote: a changed file is never parsed or decrypted.
    const stored = await localBackupFile(backup);
    await checkIntegrity(backup, stored);
    const opened = await openBackupFile(backup, stored, passphrase);
    const file = opened.file;
    try {
      const gz = /\.gz$/i.test(file);
      const custom = cfg.engine === "postgres" && (await peek(file, gz, 5)).toString("latin1") === "PGDMP";
      if (custom) {
        let listing = "";
        await runIn(
          await databaseCommands(backup.service),
          "pg_restore -l",
          fs.createReadStream(file),
          gz,
          (text) => {
            listing += `${text}\n`;
          },
          undefined,
          true,
        );
        const name = listing.match(/^;\s+dbname:\s+(.+)$/m)?.[1]?.trim() ?? main;
        const tables = [...listing.matchAll(/^\d+;\s+\d+\s+\d+\s+TABLE\s+(?!DATA\s)(\S+)\s+(\S+)\s/gm)].map((m) => `${m[1]}.${m[2]}`);
        result = { databases: [{ name: "", label: name, tables: [...new Set(tables)] }], tables: true };
      } else {
        const src = fs.createReadStream(file);
        const lines = readline.createInterface({ input: gz ? src.pipe(zlib.createGunzip()) : src, crlfDelay: Number.POSITIVE_INFINITY });
        const plan = await planSql(cfg.engine, lines).finally(() => src.destroy());
        result = { databases: plan.databases.map((d) => ({ name: d, label: d || main, tables: plan.tables?.[d] ?? [] })), tables: true };
      }
    } finally {
      await opened.done();
    }
  }
  if (contentsCache.size > 200) contentsCache.clear();
  contentsCache.set(backupId, result);
  return result;
}

/** The passphrase a service's backups are made with now (null when they are not encrypted). */
function passphraseOf(service: ServiceRow, target: string | null) {
  const stored = target ? service.composeBackups?.[target]?.passphrase : service.database?.backupPassphrase;
  return stored ? decrypt(stored) : null;
}

/**
 * The backup's file ready to read: an encrypted one is decrypted next to it into a temporary file
 * (removed by `done`), with the passphrase given, else the service's when it is the one it was made with.
 */
export async function openBackupFile(backup: typeof schema.backup.$inferSelect & { service: ServiceRow }, file: string, given?: string | null) {
  if (!file.endsWith(ENCRYPTED_SUFFIX)) return { file, done: async () => {} };
  const own = passphraseOf(backup.service, backup.target);
  const passphrase = given || (own && (!backup.keyHint || keyHint(own) === backup.keyHint) ? own : null);
  if (!passphrase) throw new Error("This backup is encrypted with another passphrase. Enter it to restore.");
  const plain = path.join(path.dirname(file), `.restoring-${crypto.randomBytes(4).toString("hex")}-${path.basename(file).slice(0, -ENCRYPTED_SUFFIX.length)}`);
  await logLine(backup.id, "Decrypting");
  await decryptFile(file, plain, passphrase);
  return { file: plain, done: () => fs.promises.rm(plain, { force: true }) };
}

export async function restoreBackup(backupId: string, opts: RestoreOptions = {}) {
  const backup = await db.query.backup.findFirst({ where: eq(schema.backup.id, backupId), with: { service: true } });
  if (!backup?.filename || (!backup.target && !backup.service.database)) throw new Error("Backup not found");
  // `service` is where the data goes: the backup's own, or another database service (opts.into).
  const service = opts.into ? await intoService(backup.service, opts.into) : backup.service;
  await db.update(schema.backup).set({ restoreStatus: "running" }).where(eq(schema.backup.id, backupId));
  try {
    const t = await targetOf(service, opts.into ? null : backup.target);
    await logLine(backupId, `Restoring into ${t.label}`);
    // Into a chosen database: the file must hold one, which goes there under that name.
    if (opts.intoDatabase) {
      const { databases } = await backupContents(backupId, opts.passphrase);
      if (databases.length !== 1)
        throw new Error(
          `The file holds ${databases.length} databases${databases.length ? ` (${databases.map((d) => d.label).join(", ")})` : ""}. Restore it from the backups list to choose where each one goes.`,
        );
      opts = { ...opts, databases: [databases[0].name], renames: { [databases[0].name]: opts.intoDatabase } };
    }
    // A Postgres backup of one database (pg_dump -Fc) goes back into the database it was taken of,
    // not the main one of today (which may have been switched to another since).
    if (backup.trigger !== "import" && !opts.into && !opts.renames?.[""] && service.database?.engine === "postgres") {
      const own = (await backupContents(backupId, opts.passphrase).catch(() => null))?.databases.find((d) => d.name === "");
      if (own?.label && own.label !== service.database.database) opts = { ...opts, renames: { ...opts.renames, "": own.label } };
    }
    // The whole backup: the server ends up holding exactly what it holds (branches stay apart).
    // Compose containers are left as they are beyond what the backup holds: Serve does not know them well enough.
    if (!backup.target && !opts.tables?.length && !opts.databases?.length) opts = { ...opts, whole: true, keep: await branchDatabases(service.id) };
    // Tables with no database named: the dump's one database, never the whole of it by its own
    // name (a MySQL dump names its database, and that would replace every table in it).
    if (opts.tables?.length && !opts.databases?.length) {
      const { databases } = await backupContents(backupId, opts.passphrase);
      if (databases.length !== 1) throw new Error("Choose the database the tables are in.");
      opts = { ...opts, databases: [databases[0].name] };
    }
    const stored = await localBackupFile(backup);
    await checkIntegrity(backup, stored);
    const opened = await openBackupFile(backup, stored, opts.passphrase);
    // A copy of a volume or folder changes it from the start: all of it.
    if (backup.target && !backup.target.startsWith("db:")) opts.onTouch?.(null);
    const {
      out: clean,
      format,
      main,
    } = await t
      .restore(
        opened.file,
        (line) => void logLine(backupId, line),
        async (ids) =>
          void (await db
            .update(schema.backup)
            .set({ restoreStopped: ids.length ? ids : null })
            .where(eq(schema.backup.id, backupId))),
        // Into its own service (an import, a backup): every database the dump names keeps that name,
        // as the apps' code may use it. Into another service, a single database becomes that one's.
        { ...opts, keepNames: opts.into ? !!opts.keepNames : !backup.target },
      )
      .finally(opened.done);
    // Database restores logged their format and output as they ran.
    if (format === "tar.gz" && clean) await logLine(backupId, clean.slice(-2000));
    // The backup had no database of the main one's name: its first one is the main one now.
    if (main && !backup.target && service.database && main !== service.database.database) {
      await db
        .update(schema.service)
        .set({ database: { ...service.database, database: main } })
        .where(eq(schema.service.id, service.id));
      await logLine(backupId, `${main} is the main database now: the connection URL names it. Redeploy the apps that use it.`);
    }
    await db.update(schema.backup).set({ restoreStatus: "success", restoredAt: new Date() }).where(eq(schema.backup.id, backupId));
    await logLine(backupId, "Restore finished");
    if (!opts.rollback)
      void notify(await orgOfService(service.id), "restore.success", {
        ok: true,
        title: `${backup.trigger === "import" ? "Import" : "Restore"} into ${t.label} finished`,
        body: backup.filename,
        url: `/projects/${service.projectId}/services/${service.id}/backups`,
        serviceId: service.id,
        data: { backupId },
      });
    return clean;
  } catch (error) {
    const message = (error as Error).message;
    await db.update(schema.backup).set({ restoreStatus: "failed", restoredAt: new Date() }).where(eq(schema.backup.id, backupId));
    await logLine(backupId, `Restore failed: ${message.slice(0, 2000)}`);
    if (!opts.rollback)
      void notify(await orgOfService(service.id), "restore.failed", {
        ok: false,
        title: `${backup.trigger === "import" ? "Import" : "Restore"} into ${service.name} failed`,
        body: message.slice(0, 400),
        url: `/projects/${service.projectId}/services/${service.id}/backups`,
        error: message.slice(0, 2000),
        serviceId: service.id,
        data: { backupId },
      });
    throw error;
  }
}

/** Largest file Serve downloads when importing from a URL. */
const MAX_IMPORT_BYTES = 20 * 1024 ** 3;

/**
 * Import job: fetch the file (URL or S3) when needed, optionally back up the current
 * data first, then restore. The import row itself becomes a restorable backup.
 */
/** File extensions Serve can restore, per engine. */
export const IMPORT_EXTENSIONS: Record<DatabaseConfig["engine"], string[]> = {
  postgres: [".dump", ".dmp", ".backup", ".sql", ".sql.gz", ".dump.gz", ".dmp.gz"],
  mysql: [".sql", ".sql.gz"],
  mariadb: [".sql", ".sql.gz"],
  mongodb: [".archive.gz", ".gz"],
  redis: [".rdb"],
  valkey: [".rdb"],
  clickhouse: [".sql", ".sql.gz"],
  influxdb: [".tar", ".tar.gz", ".tgz"],
};

/** A safe, unique file name for an imported dump. Throws when the extension is not restorable. */
/** Files a volume or folder of a stack takes: a .tar.gz of its contents. */
const ARCHIVE_EXTENSIONS = [".tar.gz", ".tgz"];

/**
 * What an import can go into, and the file types it takes: a database service, or one backup of a
 * compose stack (a database container, a volume or a folder) that is set up. Throws with what is wrong.
 */
export async function importTarget(service: ServiceRow, target: string | null) {
  if (!target) {
    if (!service.database) throw new Error("Not a database.");
    return { extensions: IMPORT_EXTENSIONS[service.database.engine], stem: service.slug };
  }
  const parsed = parseBackupKey(target);
  if (!parsed || !service.composeBackups?.[target]) throw new Error("Set up this backup of the stack first.");
  if (parsed.kind !== "db") return { extensions: ARCHIVE_EXTENSIONS, stem: `${service.slug}-${parsed.name}` };
  // A database container: the file types of its engine, read from its image.
  const { docker } = await serverOf(service);
  const [row] = await docker.listContainers({ filters: { label: [`${LABEL.service}=${service.id}`, `com.docker.compose.service=${parsed.name}`] } });
  const engine = row ? engineOfImage(row.Image) : null;
  if (!engine) throw new Error(`The ${parsed.name} container is not there or is not a database Serve can restore.`);
  return { extensions: IMPORT_EXTENSIONS[engine], stem: `${service.slug}-${parsed.name}` };
}

export function importFilename(engine: DatabaseConfig["engine"], slug: string, original: string, taken?: Set<string>) {
  return importFilenameFor(IMPORT_EXTENSIONS[engine], slug, original, taken);
}

/** File names a service's backups use already, listed or on disk: an import must not take one. */
export async function takenFilenames(serviceId: string) {
  const rows = await db.select({ filename: schema.backup.filename }).from(schema.backup).where(eq(schema.backup.serviceId, serviceId));
  const files = await fs.promises.readdir(path.join(paths.backups, serviceId)).catch(() => [] as string[]);
  return new Set([...rows.map((r) => r.filename).filter((f): f is string => !!f), ...files]);
}

/**
 * A safe file name for an imported file of one of `extensions`: its own name, or with the service
 * and the time in front when a backup of the service has that name (`taken`). Throws when it is
 * not one of them.
 */
export function importFilenameFor(extensions: string[], slug: string, original: string, taken?: Set<string>) {
  const base = path
    .basename(original)
    .toLowerCase()
    .replace(/[^a-z0-9._-]/g, "-")
    .slice(-80);
  // An encrypted backup (.enc after the usual extension) is imported as it is, decrypted when restored.
  const ext = extensions.find((e) => base.endsWith(e) || base.endsWith(`${e}${ENCRYPTED_SUFFIX}`));
  if (!ext) throw new Error(`Upload a ${extensions.join(", ")} file.`);
  if (taken && !taken.has(base)) return base;
  const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
  return `${slug}-import-${stamp}-${base}`;
}

export async function importBackup(
  backupId: string,
  opts: RestoreOptions & { receiveOnly?: boolean; backupFirst?: boolean; url?: string; s3?: { destinationId: string; key: string } },
) {
  const backup = await db.query.backup.findFirst({ where: eq(schema.backup.id, backupId), with: { service: true } });
  if (!backup?.filename || (!backup.target && !backup.service.database)) throw new Error("Import not found");
  const service = backup.service;
  const file = backupFile(service.id, backup.filename);
  try {
    if (opts.url) {
      await logLine(backupId, `Downloading ${new URL(opts.url).host}`);
      // Every hop and the connected address are checked, not only the URL the user typed.
      const { publicGet } = await import("@/server/net/public-fetch");
      const res = await publicGet(opts.url, { timeoutMs: 60_000 });
      if (res.status < 200 || res.status >= 300) {
        res.body.resume();
        throw new Error(`Download failed: HTTP ${res.status}`);
      }
      const declared = Number(res.headers["content-length"] ?? 0);
      if (declared > MAX_IMPORT_BYTES) throw new Error("The file is larger than 20 GB.");
      await fs.promises.mkdir(path.dirname(file), { recursive: true });
      let size = 0;
      const { Transform } = await import("node:stream");
      const limit = new Transform({
        transform(chunk: Buffer, _enc, cb) {
          size += chunk.length;
          cb(size > MAX_IMPORT_BYTES ? new Error("The file is larger than 20 GB.") : null, chunk);
        },
      });
      await pipeline(res.body, limit, fs.createWriteStream(file), { signal: jobSignal() });
    } else if (opts.s3) {
      const s3 = await s3For(opts.s3.destinationId);
      if (!s3) throw new Error("Backup storage not found.");
      await logLine(backupId, `Downloading ${opts.s3.key} from ${storageLabel(s3)}`);
      await fs.promises.mkdir(path.dirname(file), { recursive: true });
      await s3Download(s3, opts.s3.key.replace(/^\/+/, ""), file);
    }
    // A backup restored with a safety backup first: its own file, from the main bucket or a copy.
    if (!fs.existsSync(file) && backup.status === "success") await localBackupFile(backup);
    const { size } = await fs.promises.stat(file);
    if (!size) throw new Error("The file is empty.");
    if (backup.status !== "success") {
      await db
        .update(schema.backup)
        .set({ status: "success", size, checksum: await fileSha256(file), finishedAt: new Date() })
        .where(eq(schema.backup.id, backupId));
      await logLine(backupId, `Received ${backup.filename} (${size} bytes)`);
    }
  } catch (error) {
    if (backup.status !== "success") {
      await fs.promises.rm(file, { force: true });
      await db
        .update(schema.backup)
        .set({ status: "failed", error: (error as Error).message.slice(0, 2000), finishedAt: new Date() })
        .where(eq(schema.backup.id, backupId));
    } else await restoreNotRun(backupId, `Restore failed: ${(error as Error).message.slice(0, 2000)}`);
    throw error;
  }

  if (opts.receiveOnly) {
    await logLine(backupId, "Ready: restore it to choose where each database goes");
    return;
  }
  // Restoring from here on (the safety backup first): the import shows it right away.
  await db.update(schema.backup).set({ restoreStatus: "running" }).where(eq(schema.backup.id, backupId));
  // A dump of another engine fails before anything is backed up or replaced.
  const engine = opts.into ? null : service.database?.engine;
  const wrong = engine && !backup.target && !backup.filename.endsWith(ENCRYPTED_SUFFIX) ? await wrongEngine(engine, file, /\.gz$/i.test(file) && engine !== "mongodb") : null;
  if (wrong) {
    await restoreNotRun(backupId, wrong);
    throw new Error(wrong);
  }

  // A safety backup always comes first, so a restore that fails is undone. `backupFirst` keeps it
  // afterwards; without it, it is removed once the restore worked.
  const id = newId();
  // The whole server as it is: every database (whichever the restore touches) and, where the
  // engine has them, its users. A stack's backup takes what it always takes.
  const whole = backup.target ? backup.databases : [ALL_DATABASES];
  const withUsers = !backup.target && ["postgres", "mysql", "mariadb"].includes(service.database?.engine ?? "");
  // An import that just came in lists its safety backup under it: what was there before.
  const fresh = backup.trigger === "import" && Date.now() - backup.createdAt.getTime() < 10 * 60_000;
  const own = { id, serviceId: service.id, target: backup.target, trigger: "pre-import" as const, databases: whole };
  const row = opts.into
    ? { id, serviceId: opts.into, target: null, trigger: "pre-import" as const, databases: [ALL_DATABASES] }
    : fresh
      ? { ...own, createdAt: new Date(backup.createdAt.getTime() - 1000) }
      : own;
  await db.insert(schema.backup).values(row);
  await logLine(backupId, "Backing up the current database first (every database, table and user), so a failed restore can be undone");
  try {
    await runBackup(id, backupId, withUsers ? { users: true } : undefined);
  } catch (e) {
    await restoreNotRun(backupId, `The safety backup failed, so nothing was restored: ${(e as Error).message}`);
    throw new Error("The safety backup failed, so nothing was restored.");
  }
  // Not asked to keep: the safety backup goes once it is not needed (the restore worked, or it was put back).
  const dropSafety = async () => {
    if (opts.backupFirst) return;
    const [safety] = await db.select().from(schema.backup).where(eq(schema.backup.id, id));
    if (!safety) return;
    await deleteBackupFiles(safety).catch(() => {});
    await db.delete(schema.backup).where(eq(schema.backup.id, id));
  };
  // What the restore changed, once it started changing anything (null: everything).
  let changed: string[] | null | undefined;
  try {
    await restoreBackup(backupId, {
      onTouch: (databases) => {
        changed = databases;
      },
      users: opts.users,
      databases: opts.databases,
      renames: opts.renames,
      tables: opts.tables,
      into: opts.into,
      intoDatabase: opts.intoDatabase,
      passphrase: opts.passphrase,
    });
  } catch (error) {
    // It failed before changing anything (a wrong passphrase, a missing file…): nothing to put back.
    if (changed === undefined) {
      await logLine(backupId, "Nothing was changed: the database is as it was.");
      await dropSafety();
      throw error;
    }
    // Put back what it changed, from the safety backup: those databases (also ones it made, which
    // the safety backup lacks, are removed), or everything, with the users when they were restored.
    await logLine(backupId, `Putting ${changed ? changed.join(", ") : "the database"} back as it was before this restore, from the safety backup`);
    try {
      await restoreBackup(id, {
        users: withUsers && (changed === null || !!opts.users),
        rollback: true,
        ...(changed ? { databases: changed, alsoEmpty: changed } : {}),
      });
      await logLine(backupId, "Put back: the database is as it was before this restore.");
      await dropSafety();
    } catch (e) {
      // The only copy of what was there: kept, whatever was asked.
      await logLine(backupId, `Putting it back failed too: ${(e as Error).message}. The safety backup (Before restore) is kept in the list: restore it to get the data back.`);
    }
    throw error;
  }
  await dropSafety();
}

/**
 * A restore that stopped before restoreBackup ran. A restore with a safety backup comes here, and
 * it was marked running when it was queued: it must not stay "restoring" until the worker restarts.
 */
async function restoreNotRun(backupId: string, line: string) {
  await db
    .update(schema.backup)
    .set({ restoreStatus: "failed", restoredAt: new Date() })
    .where(and(eq(schema.backup.id, backupId), eq(schema.backup.restoreStatus, "running")));
  await logLine(backupId, line);
}
