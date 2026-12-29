import crypto from "node:crypto";
import type Docker from "dockerode";
import { networkAliases } from "@/lib/hostname";
import type { schema } from "@/server/db";
import { volumeName } from "@/server/deploy/containers";
import { demuxDockerBuffer, imageExists, LABEL, pullImage } from "@/server/docker/client";
import type { ServerCtx } from "@/server/servers/context";
import { type DbEngine, replicaInstances } from "@/server/services/types";
import { engines } from "./engines";
import type { DatabasePlan } from "./options";
import {
  assertCopyable,
  assertSpace,
  createFilling,
  dataPathOf,
  giveUp,
  inventoryDifference,
  keepOldSetting,
  keptFile,
  linesOf,
  mb,
  q,
  run,
  type Side,
  stepName,
  switchOver,
  waitReady,
} from "./pg-upgrade";

/*
 * MySQL, MariaDB and MongoDB upgrade their data in place, which cannot be taken back. So the old
 * version stops, its volume is copied file by file, and the new version upgrades the copy. It takes
 * over only when both hold the same. Everything else is as for PostgreSQL (see pg-upgrade.ts).
 *   MySQL     the server upgrades the data at its first start
 *             https://dev.mysql.com/doc/refman/9.7/en/upgrade-binary-package.html
 *   MariaDB   mariadb-upgrade, once the new server runs
 *             https://mariadb.com/kb/en/upgrading-between-major-mariadb-versions/
 *   MongoDB   the feature compatibility version set before and after
 *             https://www.mongodb.com/docs/manual/release-notes/8.0-upgrade-standalone/
 * A dump would lose more (MongoDB supports one between equal versions only) and take longer.
 */

type Service = typeof schema.service.$inferSelect;
type CopyEngine = "mysql" | "mariadb" | "mongodb";
export const upgradesOnCopy = (engine: DbEngine): engine is CopyEngine => engine === "mysql" || engine === "mariadb" || engine === "mongodb";

export type Release = [major: number, minor: number];
const text = (r: Release) => r.join(".");
const compare = (a: Release, b: Release) => a[0] - b[0] || a[1] - b[1];

/** The release a server names with --version. Null: not this engine. */
export function releaseOf(engine: CopyEngine, output: string): Release | null {
  if ((engine === "mariadb") !== /mariadb/i.test(output) && engine !== "mongodb") return null;
  const m = output.match(engine === "mongodb" ? /db version v(\d+)\.(\d+)/ : /\bVer (\d+)\.(\d+)/);
  return m ? [Number(m[1]), Number(m[2])] : null;
}

/** MySQL's long-term releases: an upgrade may reach the next one, never pass it (https://dev.mysql.com/doc/refman/26.10/en/upgrade-paths.html). */
const MYSQL_LTS: Release[] = [
  [8, 0],
  [8, 4],
  [9, 7],
  [28, 4],
];

/** The release to upgrade to first, when the engine cannot go straight from one to the other. MariaDB always can. */
export function releaseBetween(engine: CopyEngine, from: Release, to: Release): string | null {
  if (engine === "mysql") {
    const lts = MYSQL_LTS.find((r) => compare(from, r) < 0 && compare(r, to) < 0);
    return lts ? text(lts) : null;
  }
  return engine === "mongodb" && to[0] > from[0] + 1 ? String(from[0] + 1) : null;
}

/** MongoDB 8.3 opens data of 8.0, not of 7.0: 8.0 opens the copy first. */
export const mongoStep = (from: Release, to: Release): Release | null => (to[0] === from[0] + 1 && to[1] > 0 ? [to[0], 0] : null);

/** Whether a MySQL configuration turns on the old sign-in plugin (off by default in 8.4, gone in 9.0). */
export const nativePasswordOn = (config: string) => /^\s*(--)?mysql[-_]native[-_]password(\s*=\s*(on|1|true|force|force_plus_permanent))?\s*$/im.test(config);

/** Runs the server's --version from an image, on nothing. */
async function imageRelease(d: Docker, engine: CopyEngine, image: string) {
  const c = await d.createContainer({
    Image: image,
    Entrypoint: engines[engine].server,
    Cmd: ["--version"],
    Labels: { [LABEL.managed]: "true", [LABEL.kind]: "helper" },
    HostConfig: { NetworkMode: "none" },
  });
  try {
    const started = await c.start().then(
      () => true,
      (e: Error) => {
        // An image without this server at all.
        if (/executable file not found|no such file/i.test(e.message)) return false;
        throw e;
      },
    );
    if (started) await c.wait();
    const release = started ? releaseOf(engine, demuxDockerBuffer((await c.logs({ stdout: true, stderr: true })) as unknown as Buffer)) : null;
    if (!release) throw new Error(`${image} does not run ${engines[engine].label}. Serve cannot change a database to another engine.`);
    return release;
  } finally {
    await c.remove({ force: true, v: true }).catch(() => {});
  }
}

/* ---------------------------------- MySQL and MariaDB ---------------------------------- */

const sql = (s: Side, client: string, statements: string) =>
  run(
    s,
    `${client} -uroot -N -B -r --default-character-set=utf8mb4`,
    (async function* () {
      yield Buffer.from(statements);
    })(),
  );

const SYSTEM = "('mysql', 'sys', 'information_schema', 'performance_schema')";
/** The servers' own accounts; a new version may add some. */
const ACCOUNTS = "User NOT IN ('mysql.sys', 'mysql.session', 'mysql.infoschema', 'mariadb.sys', 'PUBLIC')";
/** MEMORY tables are empty after any restart; the others hold no rows of their own. */
const NO_ROWS = "('MEMORY', 'BLACKHOLE', 'FEDERATED', 'CONNECT', 'SPIDER')";

/** What a MySQL or MariaDB server holds, one line each. The password's hash is only compared, never shown. */
export const MY_INVENTORY = `SET SESSION sql_mode = '';
SELECT CONCAT('database ', SCHEMA_NAME) FROM information_schema.SCHEMATA WHERE SCHEMA_NAME NOT IN ${SYSTEM};
SELECT CONCAT(LOWER(TABLE_TYPE), ' ', TABLE_SCHEMA, '.', TABLE_NAME) FROM information_schema.TABLES WHERE TABLE_SCHEMA NOT IN ${SYSTEM};
SELECT CONCAT(LOWER(ROUTINE_TYPE), ' ', ROUTINE_SCHEMA, '.', ROUTINE_NAME) FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA NOT IN ${SYSTEM};
SELECT CONCAT('trigger ', TRIGGER_SCHEMA, '.', TRIGGER_NAME) FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA NOT IN ${SYSTEM};
SELECT CONCAT('event ', EVENT_SCHEMA, '.', EVENT_NAME) FROM information_schema.EVENTS WHERE EVENT_SCHEMA NOT IN ${SYSTEM};
SELECT CONCAT('user ', User, '@', Host, ' ', plugin, ' ', LEFT(SHA2(COALESCE(authentication_string, ''), 256), 8)) FROM mysql.user WHERE ${ACCOUNTS};
SELECT DISTINCT CONCAT('sign-in plugin ', plugin) FROM mysql.user WHERE ${ACCOUNTS} AND CONVERT(plugin USING utf8mb4) COLLATE utf8mb4_bin IN (SELECT CONVERT(PLUGIN_NAME USING utf8mb4) COLLATE utf8mb4_bin FROM information_schema.PLUGINS WHERE PLUGIN_STATUS = 'ACTIVE');
SELECT CONCAT('database rights ', COUNT(*)) FROM mysql.db WHERE ${ACCOUNTS};
SELECT CONCAT('table rights ', COUNT(*)) FROM mysql.tables_priv WHERE ${ACCOUNTS};
SELECT CONCAT('column rights ', COUNT(*)) FROM mysql.columns_priv WHERE ${ACCOUNTS};
SELECT CONCAT('routine rights ', COUNT(*)) FROM mysql.procs_priv WHERE ${ACCOUNTS};
`;
/** Statements that count each table's rows. */
const MY_COUNTS = `SET SESSION sql_mode = '';
SELECT CONCAT('SELECT CONCAT(', QUOTE(CONCAT('rows ', TABLE_SCHEMA, '.', TABLE_NAME, ' ')), ', COUNT(*)) FROM \`', REPLACE(TABLE_SCHEMA, '\`', '\`\`'), '\`.\`', REPLACE(TABLE_NAME, '\`', '\`\`'), '\`;') FROM information_schema.TABLES WHERE TABLE_SCHEMA NOT IN ${SYSTEM} AND TABLE_TYPE IN ('BASE TABLE', 'SYSTEM VERSIONED') AND COALESCE(ENGINE, '') NOT IN ${NO_ROWS};`;

/* --------------------------------------- MongoDB --------------------------------------- */

/** Runs a script as the admin, who signs in inside it: nothing secret in the arguments. */
const mongo = async (s: Side, tls: string, script: string) =>
  (
    await run(s, `mongosh --quiet --norc${tls} --eval ${q(`const a = db.getSiblingDB("admin"); a.auth(process.env.SERVE_USER, process.env.SERVE_PASSWORD);\n${script}\n;void 0;`)}`)
  ).trim();

/** A replica set of one becomes writable a moment after its start; without one it is at once. */
const MONGO_WRITABLE = `for (let i = 0; i < 60 && !db.hello().isWritablePrimary; i++) sleep(1000);
if (!db.hello().isWritablePrimary) throw new Error("the database did not become its replica set's primary");`;
const MONGO_LEVEL = "print(a.adminCommand({ getParameter: 1, featureCompatibilityVersion: 1 }).featureCompatibilityVersion.version);";
const mongoSetLevel = (r: Release) => `${MONGO_WRITABLE}\na.adminCommand({ setFeatureCompatibilityVersion: "${text(r)}"${r[0] >= 7 ? ", confirm: true" : ""} });`;

/** What a MongoDB server holds. Views and time series count as such; their internal collections change between versions. */
export const MONGO_INVENTORY = `const digest = (x) => require("crypto").createHash("sha256").update(EJSON.stringify(x)).digest("hex").slice(0, 8);
for (const { name } of a.adminCommand({ listDatabases: 1, nameOnly: true }).databases) {
  if (name === "local" || name === "config") continue;
  const d = db.getSiblingDB(name);
  for (const c of d.getCollectionInfos()) {
    if (/^system\\./.test(c.name) && c.name !== "system.js") continue;
    const at = JSON.stringify(name + "." + c.name);
    print(c.type + " " + at);
    if (c.type === "view") continue;
    for (const i of d.getCollection(c.name).getIndexes()) print("index " + at + " " + JSON.stringify(i.name) + " " + EJSON.stringify(i.key));
    print("rows " + at + " " + d.getCollection(c.name).countDocuments({}));
  }
}
for (const u of a.getCollection("system.users").find()) print("user " + JSON.stringify(u._id) + " " + digest([u.credentials, u.roles]));
for (const r of a.getCollection("system.roles").find()) print("role " + JSON.stringify(r._id) + " " + digest([r.privileges, r.roles]));`;

/* --------------------------------------- Both ------------------------------------------ */

async function inventory(s: Side, engine: CopyEngine, tls: string) {
  const client = engine === "mariadb" ? "mariadb" : "mysql";
  const found = engine === "mongodb" ? await mongo(s, tls, MONGO_INVENTORY) : await sql(s, client, MY_INVENTORY);
  const counts = engine === "mongodb" ? "" : await sql(s, client, await sql(s, client, MY_COUNTS));
  const all = `${found.trim()}\n${counts.trim()}`;
  const rows = linesOf(all).filter((l) => l.startsWith("rows "));
  return { text: all, tables: rows.length, rows: rows.reduce((n, l) => n + Number(l.slice(l.lastIndexOf(" ") + 1)), 0) };
}

/** Stops a server and makes sure it wrote everything: only cleanly closed data may be opened by another version. */
async function stopCleanly(c: Docker.Container, what: string) {
  await c.stop({ t: 600 });
  const { State } = await c.inspect();
  if (State.ExitCode !== 0) throw new Error(`${what} did not shut down cleanly (code ${State.ExitCode}).`);
}

const COPY_FROM = "/serve-old-data";

/**
 * Called before a deploy replaces a MySQL, MariaDB or MongoDB container. When the new image is a
 * later release than the old one, upgrades a copy of the data and returns the settings to start
 * with; null when there is nothing to do. `finish` removes the old container once the new one is up.
 */
export async function upgradeOnCopy(
  service: Service,
  server: ServerCtx,
  plan: DatabasePlan,
  serviceDir: string,
  log: { step: (s: string) => void; line: (s: string) => void },
  signal?: AbortSignal,
  keptNames: string[] = [],
) {
  const cfg = service.database!;
  const engine = cfg.engine as CopyEngine;
  const { label, server: program } = engines[engine];
  const d = server.docker;
  const info = await d
    .getContainer(service.slug)
    .inspect()
    .catch(() => null);
  if (!info || info.Config.Labels?.[LABEL.service] !== service.id) return null;
  if (info.Image === (await d.getImage(plan.image).inspect()).Id) return null;
  const refuse = async (message: string) => {
    await keepOldSetting(service, info.Config.Image);
    return new Error(message);
  };
  const [from, to] = await Promise.all([imageRelease(d, engine, info.Image), imageRelease(d, engine, plan.image)]).catch(async (e: Error) => {
    throw await refuse(e.message);
  });
  if (compare(from, to) === 0) return null;

  const old = d.getContainer(info.Id);
  const side = (c: Docker.Container): Side => ({
    c,
    env: engine === "mongodb" ? [`SERVE_USER=${plan.creds.username}`, `SERVE_PASSWORD=${plan.creds.password}`] : [`MYSQL_PWD=${plan.creds.password}`],
    password: plan.creds.password,
    signal,
  });
  // The old container may have another TLS setting than the one being deployed.
  const tlsOf = (cmd?: string[] | null) => (cmd?.includes("requireTLS") ? " --tls --tlsAllowInvalidCertificates" : "");
  const [oldTls, newTls] = [tlsOf(info.Config.Cmd), tlsOf(plan.cmd)];
  const client = engine === "mariadb" ? "mariadb" : "mysql";
  const ready = (tls: string) =>
    engine === "mongodb"
      ? `mongosh --quiet --norc${tls} --eval 'db.adminCommand("ping").ok' | grep -q 1`
      : `${client}-admin ping -h 127.0.0.1 -uroot --silent`.replace("mysql-admin", "mysqladmin");
  const a = side(old);

  if (compare(to, from) < 0) {
    // An earlier try with a version that cannot open the data left a container that does not start:
    // the way back must stay open. MySQL and MongoDB refuse newer data themselves, MariaDB does not.
    const works =
      engine === "mariadb" ||
      (await (async () => {
        if (!info.State.Running) await old.start();
        await waitReady(a, label, ready(oldTls));
      })().then(
        () => true,
        () => false,
      ));
    signal?.throwIfAborted();
    if (!works) return null;
    throw await refuse(`The data is from ${label} ${text(from)}, and ${label} ${text(to)} cannot open it. Nothing was changed: the database stays on ${text(from)}.`);
  }
  const between = releaseBetween(engine, from, to);
  if (between) throw await refuse(`${label} ${text(from)} cannot go straight to ${text(to)}. Upgrade to ${between} first.`);

  log.step(`Upgrading the data from ${label} ${text(from)} to ${text(to)}`);
  const dataPath = dataPathOf(cfg);
  // The new version's configuration, beside the old one's: the old version may have to start again.
  const next = plan.files.filter((f) => plan.binds.some((b) => b.startsWith(`${f.path}:`)));
  const nextPath = (file: string) => `${file}.upgrade`;
  try {
    await assertCopyable(service);
    const oldVolume = info.Mounts.find((m) => m.Type === "volume" && m.Destination === dataPath)?.Name;
    if (!oldVolume || oldVolume !== (cfg.dataVolume || volumeName(service.slug, "data")))
      throw new Error("The data mount path changed too. Change it and the version in separate deploys.");
    if (engine === "mongodb" && replicaInstances(service).length)
      throw new Error("Serve cannot upgrade MongoDB with read replicas. Turn them off, upgrade, then turn them on again.");
    if (!info.State.Running) await old.start();
    await waitReady(a, `${label} ${text(from)}`, ready(oldTls));

    // MongoDB opens only data the version before it has marked as its own.
    const steps: { image: string; release: Release }[] = [];
    if (engine === "mongodb") {
      const members = await mongo(a, oldTls, `${MONGO_WRITABLE}\nlet n = 1;\ntry { n = a.adminCommand({ replSetGetConfig: 1 }).config.members.length; } catch {}\nprint(n);`);
      if (members !== "1") throw new Error("This database is in a replica set with other members. Remove them first.");
      if ((await mongo(a, oldTls, MONGO_LEVEL)) !== text(from)) steps.push({ image: info.Image, release: from });
      const step = mongoStep(from, to);
      if (step) steps.push({ image: `${engines.mongodb.image}:${text(step)}`, release: step });
    } else {
      if ((await sql(a, client, "SHOW REPLICA STATUS;")).trim()) throw new Error("This database follows another one. Stop its replication first.");
      if ((await sql(a, client, "XA RECOVER;")).trim()) throw new Error("This database has unfinished XA transactions. Commit or roll them back first.");
      const config = [...(plan.cmd ?? []), ...plan.files.map((f) => f.content)].join("\n");
      if (engine === "mysql" && compare(to, [8, 4]) >= 0 && (to[0] >= 9 || !nativePasswordOn(config))) {
        const users = linesOf(await sql(a, client, `SELECT CONCAT(User, '@', Host) FROM mysql.user WHERE plugin = 'mysql_native_password' AND ${ACCOUNTS};`));
        if (users.length)
          throw new Error(
            `MySQL ${text(to)} does not accept mysql_native_password, which ${users.slice(0, 5).join(", ")}${users.length > 5 ? ` and ${users.length - 5} more` : ""} sign${users.length === 1 ? "s" : ""} in with. Change to caching_sha2_password first.`,
          );
      }
    }
    const size = Number((await run(a, `du -sk ${q(dataPath)} | cut -f1`)).trim()) * 1024;
    await assertSpace(a, dataPath, size);
    for (const { image } of steps)
      if (!(await imageExists(image, d))) {
        log.step(`Pulling ${image}, which has to open the data in between`);
        await pullImage(image, log.line, null, d);
      }
    signal?.throwIfAborted();

    // Made before the database goes offline: undoing starts from it (see undoUpgrade).
    const volume = volumeName(service.slug, `data-v${text(to)}-${crypto.randomBytes(3).toString("hex")}`);
    for (const f of next) await server.fs.writeFile(nextPath(f.path), f.content, f.mode);
    const hosts = [...networkAliases(service), ...keptNames];
    const fresh = await createFilling(
      service,
      server,
      {
        image: plan.image,
        env: plan.env,
        // Nothing may change the data while it is compared.
        cmd: engine === "mongodb" ? plan.cmd : [...(plan.cmd ?? program!), "--event-scheduler=OFF"],
        binds: plan.binds.map((b) => next.reduce((x, f) => (x.startsWith(`${f.path}:`) ? nextPath(f.path) + x.slice(f.path.length) : x), b)),
        dataMountPath: dataPath,
      },
      volume,
      serviceDir,
      keptNames,
      { hosts, readOnlyExtras: true },
    );
    const step = (image: string, binds: string[], opts: Partial<Docker.ContainerCreateOptions> = {}) =>
      createFilling(
        service,
        server,
        {
          image,
          env: Object.fromEntries((info.Config.Env ?? []).map((e) => [e.slice(0, e.indexOf("=")), e.slice(e.indexOf("=") + 1)])),
          cmd: info.Config.Cmd ?? undefined,
          binds,
          dataMountPath: dataPath,
        },
        volume,
        serviceDir,
        keptNames,
        { name: stepName(service), hosts, readOnlyExtras: true, container: opts },
      );

    log.step(`Copying ${mb(size)} (the database is offline until this is done)`);
    for (const name of Object.keys(info.NetworkSettings.Networks ?? {})) await d.getNetwork(name).disconnect({ Container: old.id, Force: true });
    if (engine === "mongodb") {
      await mongo(a, oldTls, "a.adminCommand({ setParameter: 1, ttlMonitorEnabled: false });");
      // It may end this session too.
      await mongo(a, oldTls, "try { a.adminCommand({ killAllSessions: [] }); } catch {}").catch(() => signal?.throwIfAborted());
    } else {
      if ((await sql(a, client, "SELECT @@GLOBAL.event_scheduler;")).trim() === "ON") await sql(a, client, "SET GLOBAL event_scheduler = OFF;");
      const others = linesOf(await sql(a, client, "SELECT ID FROM information_schema.PROCESSLIST WHERE ID <> CONNECTION_ID() AND USER NOT IN ('system user', 'event_scheduler');"));
      // One that ended by itself meanwhile is an error, and fine.
      for (const id of others) await sql(a, client, `KILL ${Number(id)};`).catch(() => signal?.throwIfAborted());
      await sql(a, client, "SET GLOBAL innodb_fast_shutdown = 1;");
    }
    const before = await inventory(a, engine, oldTls);
    await stopCleanly(old, `${label} ${text(from)}`);

    const copier = await step(info.Image, [`${oldVolume}:${COPY_FROM}:ro`], {
      Entrypoint: ["sh", "-c", `cp -a ${COPY_FROM}/. ${q(`${dataPath}/`)} && sync`],
      Cmd: [],
      User: "0",
    });
    await copier.start();
    for (;;) {
      signal?.throwIfAborted();
      const { State } = await copier.inspect();
      if (!State.Running) {
        if (State.ExitCode === 0) break;
        const said = demuxDockerBuffer((await copier.logs({ stdout: true, stderr: true, tail: 3 })) as unknown as Buffer).trim();
        throw new Error(`The data could not be copied: ${said || `code ${State.ExitCode}`}`);
      }
      await new Promise((r) => setTimeout(r, 500));
    }
    await copier.remove({ v: true });

    const oldBinds = (info.HostConfig.Binds ?? []).filter((b) => b.endsWith(":ro") && b.startsWith(`${serviceDir}/`));
    for (const { image, release } of steps) {
      log.line(`Preparing the copy with ${label} ${text(release)}`);
      const c = await step(image, oldBinds);
      await c.start();
      await waitReady(side(c), `${label} ${text(release)}`, ready(oldTls), 60);
      await mongo(side(c), oldTls, mongoSetLevel(release));
      await stopCleanly(c, `${label} ${text(release)}`);
      await c.remove({ v: true });
    }

    log.step(`Starting ${label} ${text(to)} on the copy`);
    const b = side(fresh);
    await fresh.start();
    // Rebuilding the system tables, or many tables, takes a while.
    await waitReady(b, `${label} ${text(to)}`, ready(newTls), 60);
    if (engine === "mongodb") await mongo(b, newTls, `a.adminCommand({ setParameter: 1, ttlMonitorEnabled: false });\n${mongoSetLevel(to)}`);
    if (engine === "mariadb") await run(b, "mariadb-upgrade -uroot");

    log.step("Checking the copy");
    const after = await inventory(b, engine, newTls);
    const difference = inventoryDifference(before.text, after.text);
    if (difference) throw new Error(`The copy is not the same as the original (${difference}).`);
    const things = engine === "mongodb" ? ["collection", "document"] : ["table", "row"];
    log.line(
      `Both versions hold the same: ${before.tables} ${things[0]}${before.tables === 1 ? "" : "s"}, ${before.rows.toLocaleString("en")} ${things[1]}${before.rows === 1 ? "" : "s"}`,
    );

    log.step(`Switching to ${label} ${text(to)}`);
    await stopCleanly(fresh, `${label} ${text(to)}`);
    signal?.throwIfAborted();
    // The deploy writes the new configuration next: the old one is kept for as long as it may be needed.
    for (const f of next) {
      const was = await server.fs.readFile(f.path).catch(() => null);
      if (was === null) await server.fs.rm(keptFile(f.path));
      else await server.fs.writeFile(keptFile(f.path), was, f.mode);
    }
    const switched = await switchOver(service, server, old, info.Config.Image, fresh, volume, log.line);
    return {
      ...switched,
      finish: async () => {
        await switched.finish();
        for (const f of next) await server.fs.rm(keptFile(f.path));
      },
    };
  } catch (error) {
    await giveUp(service, server, info.Config.Image, log.line, keptNames);
    throw error;
  } finally {
    for (const f of next) await server.fs.rm(nextPath(f.path)).catch(() => {});
  }
}
