import crypto from "node:crypto";
import path from "node:path";
import { PassThrough, type Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { and, eq, or } from "drizzle-orm";
import type Docker from "dockerode";
import { networkAliases } from "@/lib/hostname";
import { db, schema } from "@/server/db";
import { createSpec, mountBinds, volumeName } from "@/server/deploy/containers";
import { execExitCode, LABEL, removeContainer } from "@/server/docker/client";
import { ensureEnvNetwork, envNetworkName } from "@/server/docker/networks";
import { newId } from "@/server/id";
import type { ServerCtx } from "@/server/servers/context";
import type { DatabaseConfig, DbEngine } from "@/server/services/types";
import { engines, pgDbname } from "./engines";
import type { DatabasePlan } from "./options";

/*
 * A new major version of PostgreSQL cannot open the data of an older one. A deploy that would do
 * that copies the data first: the new version starts empty beside the old one, gets a full dump
 * (databases, users, rights), and takes over only when both hold the same. The old database is cut
 * off from its networks meanwhile, so nothing written during the copy is lost; its volume is kept.
 * Whatever goes wrong, the old database runs again as it was.
 */

type Service = typeof schema.service.$inferSelect;

export const q = (s: string) => `'${s.replace(/'/g, `'\\''`)}'`;
/** The new version while it is filled, and the old container between the switch and the new one's first start. */
export const newName = (s: Service) => `${s.slug}-upgrade`;
/** Old private hostnames the database still answers to (see oldNames), noted on the new version while it is filled. */
export const NAMES_LABEL = "serve.old-names";
const oldName = (s: Service) => `${s.slug}-before-upgrade`;
/** What works on the copy before the new version starts on it (MySQL, MariaDB, MongoDB: see copy-upgrade.ts). */
export const stepName = (s: Service) => `${s.slug}-upgrade-step`;
/** The old version's configuration file, kept beside the new one until the new version is up. */
export const keptFile = (file: string) => `${file}.before-upgrade`;

/** Tables, sequences and the like that belong to the user: not PostgreSQL's own, nor an extension's. */
const OWN = (table: string, oid: string) =>
  `n.nspname !~ '^pg_' AND n.nspname <> 'information_schema' AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid = '${table}'::regclass AND d.objid = ${oid} AND d.deptype = 'e')`;

/** What a database holds, one line each, the same on both versions when the copy is complete. */
export const INVENTORY_SQL = `
SELECT 'kind ' || c.relkind::text || ' ' || count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind IN ('r','p','v','m','S','i','I','f') AND ${OWN("pg_class", "c.oid")} GROUP BY c.relkind ORDER BY 1;
SELECT 'functions ' || count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE ${OWN("pg_proc", "p.oid")};
SELECT 'triggers ' || count(*) FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace WHERE NOT t.tgisinternal AND ${OWN("pg_class", "c.oid")};
SELECT 'large objects ' || count(*) FROM pg_largeobject_metadata;
SELECT format('SELECT %L || count(*) FROM ONLY %I.%I', 'rows ' || quote_ident(n.nspname) || '.' || quote_ident(c.relname) || ' ', n.nspname, c.relname) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind IN ('r','m') AND (c.relkind <> 'm' OR c.relispopulated) AND ${OWN("pg_class", "c.oid")} ORDER BY n.nspname COLLATE "C", c.relname COLLATE "C" \\gexec
SELECT format('SELECT %L || last_value || is_called FROM %I.%I', 'sequence ' || quote_ident(n.nspname) || '.' || quote_ident(c.relname) || ' ', n.nspname, c.relname) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind = 'S' AND ${OWN("pg_class", "c.oid")} ORDER BY n.nspname COLLATE "C", c.relname COLLATE "C" \\gexec
`;

/** The first thing two inventories do not share, or null when they are the same. */
export function inventoryDifference(before: string, after: string): string | null {
  const [a, b] = [new Set(linesOf(before)), new Set(linesOf(after))];
  const lost = [...a].find((l) => !b.has(l));
  const extra = [...b].find((l) => !a.has(l));
  if (!lost && !extra) return null;
  return [lost && `before: ${lost}`, extra && `after: ${extra}`].filter(Boolean).join(", ");
}

/** The version setting (or custom image) that runs this image again. */
export function versionOfImage(ref: string, engine: DbEngine = "postgres"): Pick<DatabaseConfig, "version" | "image"> | { image: string } {
  const [name, tag] = [ref.slice(0, ref.lastIndexOf(":")), ref.slice(ref.lastIndexOf(":") + 1)];
  return name === engines[engine].image && engines[engine].versions.includes(tag) ? { version: tag, image: null } : { image: ref };
}

const envOf = (info: { Config: { Env?: string[] | null } }, key: string) => info.Config.Env?.find((e) => e.startsWith(`${key}=`))?.slice(key.length + 1);

/** The PostgreSQL major version whose data a container holds, running or not; null when it has none yet. */
async function dataMajor(c: Docker.Container, pgdata: string) {
  const tar = (await c.getArchive({ path: `${pgdata}/PG_VERSION` }).catch((e: { statusCode?: number }) => {
    if (e.statusCode === 404) return null;
    throw e;
  })) as Readable | null;
  if (!tar) return null;
  const chunks: Buffer[] = [];
  for await (const chunk of tar) chunks.push(chunk as Buffer);
  // One small file: its content starts after the 512-byte tar header.
  return Number.parseInt(Buffer.concat(chunks).subarray(512, 520).toString(), 10) || null;
}

/** stdout of a Docker exec, read only as fast as it is taken (a dump can be larger than the memory). */
async function* stdoutOf(stream: Readable, onStderr: (text: string) => void) {
  let rest: Buffer = Buffer.alloc(0);
  for await (const chunk of stream) {
    rest = rest.length ? Buffer.concat([rest, chunk as Buffer]) : (chunk as Buffer);
    while (rest.length >= 8) {
      const size = rest.readUInt32BE(4);
      if (rest.length < 8 + size) break;
      const data = rest.subarray(8, 8 + size);
      if (rest[0] === 2) onStderr(data.toString());
      else yield data;
      rest = rest.subarray(8 + size);
    }
  }
}

/** A command that ran and said why it failed (a pipe that closed says nothing). */
export class CommandError extends Error {}

/** A version of the database, and how its admin signs in (`env`: for the commands run in it). */
export type Side = { c: Docker.Container; env: string[]; password: string; signal?: AbortSignal };

/** Runs a shell command as the database's admin; `input` goes to its stdin. Its output, or an error with what it said. */
export async function run(s: Side, command: string, input?: AsyncIterable<Buffer>, out?: (output: AsyncIterable<Buffer>) => Promise<void>) {
  s.signal?.throwIfAborted();
  // Docker keeps the connection open, for up to a minute, when a command fails before it read all its
  // input. So the command says itself that it failed.
  const failed = `failed-${crypto.randomBytes(8).toString("hex")}`;
  const exec = await s.c.exec({
    Cmd: ["sh", "-c", input ? `(\n${command}\n)\nc=$?; [ $c = 0 ] || echo ${failed} >&2; exit $c` : command],
    AttachStdin: !!input,
    AttachStdout: true,
    AttachStderr: true,
    Env: s.env,
  });
  const stream = (await exec.start({ hijack: true, stdin: !!input })) as unknown as Readable & NodeJS.WritableStream;
  const stop = () => stream.destroy(new Error("Deployment cancelled"));
  s.signal?.addEventListener("abort", stop, { once: true });
  let text = "";
  let errors = "";
  let stopped = false;
  const output = stdoutOf(stream, (e) => {
    errors = (errors + e).slice(-20_000);
    if (!input || !errors.includes(failed)) return;
    errors = errors.replace(failed, "");
    stopped = true;
    stream.destroy();
  });
  try {
    const reading = out
      ? out(output)
      : (async () => {
          for await (const chunk of output) text += chunk.toString();
        })();
    let writing = !!input;
    const written = input
      ? pipeline(input, stream, { end: false }).then(
          () => void stream.end(),
          (e: Error) => e,
        )
      : null;
    written?.then(() => (writing = false));
    const read = await reading.then(
      () => null,
      (e: Error) => e,
    );
    // A command that stopped before it read all its input: nobody takes the rest.
    if (writing) stream.destroy();
    const unwritten = await written;
    s.signal?.throwIfAborted();
    if (read && !stopped) throw read;
    const code = await execExitCode(exec, 60_000);
    if (code !== 0) {
      const lines = errors.replaceAll(s.password, "***").trim().split("\n");
      const at = lines.findIndex((l) => /ERROR|FATAL|[Ee]rror:/.test(l));
      throw new CommandError(lines.slice(Math.max(0, at), Math.max(0, at) + 3).join("\n") || `The command stopped with code ${code}.`);
    }
    if (unwritten) throw unwritten;
    return text;
  } finally {
    s.signal?.removeEventListener("abort", stop);
  }
}

const psql = (database: string) => `psql -X -A -t -q -v ON_ERROR_STOP=1 -d ${q(pgDbname(database))}`;
const query = async (s: Side, database: string, sql: string) => (await run(s, `printf '%s' ${q(sql)} | ${psql(database)}`)).trim();
export const linesOf = (text: string) => text.split("\n").filter(Boolean);

/** `ready` asks over TCP: while the image sets up its data, its server answers on the socket only. */
export async function waitReady(s: Side, what: string, ready = "pg_isready -q -h 127.0.0.1", minutes = 3) {
  for (const started = Date.now(); Date.now() - started < minutes * 60_000; ) {
    s.signal?.throwIfAborted();
    if (
      await run(s, ready).then(
        () => true,
        () => false,
      )
    )
      return;
    const { State } = await s.c.inspect();
    if (!State.Running || State.Restarting) {
      const logs = (await s.c.logs({ stdout: true, stderr: true, tail: 12 })) as unknown as Buffer;
      const { demuxDockerBuffer } = await import("@/server/docker/client");
      throw new Error(`${what} did not start:\n${demuxDockerBuffer(logs).trim()}`);
    }
    await new Promise((r) => setTimeout(r, 1000));
  }
  throw new Error(`${what} did not accept connections within ${minutes} minutes.`);
}

/** Everything both versions must agree on. */
async function inventory(s: Side) {
  const databases = linesOf(await query(s, "postgres", `SELECT datname FROM pg_database WHERE NOT datistemplate ORDER BY datname COLLATE "C"`));
  const all = [
    ...linesOf(await query(s, "postgres", `SELECT 'role ' || rolname FROM pg_roles WHERE rolname !~ '^pg_' ORDER BY 1`)),
    ...linesOf(
      await query(
        s,
        "postgres",
        `SELECT 'database ' || datname || ' ' || pg_encoding_to_char(encoding) || ' ' || datcollate FROM pg_database WHERE NOT datistemplate AND datname <> 'postgres' ORDER BY 1`,
      ),
    ),
  ];
  let rows = 0;
  for (const name of databases) {
    const found = linesOf(await query(s, name, INVENTORY_SQL));
    for (const l of found) if (l.startsWith("rows ")) rows += Number(l.slice(l.lastIndexOf(" ") + 1));
    all.push(...found.map((l) => `${name}: ${l}`));
  }
  return { text: all.join("\n"), databases: databases.length, tables: all.filter((l) => l.includes(": rows ")).length, rows };
}

/** Attaches the database to its networks again, as its container was made (see startContainer). */
async function connect(service: Service, server: ServerCtx, c: Docker.Container, keptNames: string[]) {
  const networks = [
    { name: await ensureEnvNetwork(service.environmentId, server), aliases: [...new Set([...networkAliases(service), ...keptNames])] },
    ...(service.runtime.networks ?? []),
  ];
  const joined = Object.keys((await c.inspect()).NetworkSettings.Networks ?? {});
  for (const n of networks.filter((x) => !joined.includes(x.name)))
    await server.docker
      .getNetwork(n.name)
      .connect({ Container: c.id, EndpointConfig: { Aliases: n.aliases } })
      .catch((e: Error) => {
        if (!/not found|no such network/i.test(e.message)) throw e;
      });
}

/**
 * Puts the old database back after an upgrade that failed or was cut off by a restart: read from
 * what is on the server, so it needs nothing the stopped process knew. False: there was nothing to put back.
 */
export function undoUpgrade(serviceId: string, server: ServerCtx, line: (s: string) => void = () => {}, keptNames?: string[]): Promise<boolean> {
  // A deploy past its time limit is undone by itself and by the worker: once is enough.
  let undo = undoing.get(serviceId);
  if (!undo) {
    undo = undoNow(serviceId, server, line, keptNames).finally(() => undoing.delete(serviceId));
    undoing.set(serviceId, undo);
  }
  return undo;
}

/** The engines whose data is copied for a new version. */
const UPGRADES: DbEngine[] = ["postgres", "mysql", "mariadb", "mongodb"];
/** Where the data volume is mounted, for the engines other than PostgreSQL (whose containers say it: PGDATA). */
export const dataPathOf = (cfg: DatabaseConfig) => (cfg.dataMountPath?.trim() || engines[cfg.engine].dataPath).replace(/\/+$/, "");

const undoing = new Map<string, Promise<boolean>>();

async function undoNow(serviceId: string, server: ServerCtx, line: (s: string) => void, knownNames?: string[]) {
  const d = server.docker;
  const [service] = await db.select().from(schema.service).where(eq(schema.service.id, serviceId));
  const cfg = service?.database;
  if (!cfg || !UPGRADES.includes(cfg.engine)) return false;
  const look = async (name: string) => {
    const info = await d
      .getContainer(name)
      .inspect()
      .catch((e: { statusCode?: number }) => {
        if (e.statusCode === 404) return null;
        throw e;
      });
    return info?.Config.Labels?.[LABEL.service] === service.id ? info : null;
  };
  const [filling, renamed, current] = [await look(newName(service)), await look(oldName(service)), await look(service.slug)];
  if (!filling && !renamed) return false;
  // The innermost volume that holds the data: PostgreSQL's images also declare one around it.
  const mountOf = (i: Docker.ContainerInspectInfo) =>
    i.Mounts.filter((m) => m.Type === "volume" && (cfg.engine === "postgres" ? (envOf(i, "PGDATA") ?? "/").startsWith(m.Destination) : m.Destination === dataPathOf(cfg))).sort(
      (x, y) => y.Destination.length - x.Destination.length,
    )[0]?.Name;
  const config = engines[cfg.engine].config;
  const configFile = config.kind === "file" ? path.posix.join(server.paths.service(service.id), "config", config.file) : null;
  // Cut off after the switch: the new version may be up, with new data already. Then the upgrade is
  // done, and only the old container is left. It gets a minute to answer before the old one returns.
  if (renamed && current?.State.Running && cfg.dataVolume && mountOf(current) === cfg.dataVolume) {
    for (let i = 0; i < 60; i++) {
      const { State } = await d.getContainer(current.Id).inspect();
      if (!State.Running) break;
      if (State.Health?.Status === "healthy") {
        if (filling) await d.getContainer(filling.Id).remove({ force: true, v: true });
        await d.getContainer(renamed.Id).remove({ force: true, v: false });
        if (configFile) await server.fs.rm(keptFile(configFile));
        return false;
      }
      await new Promise((r) => setTimeout(r, 1000));
    }
  }
  const old = renamed ?? current;
  if (!old) return false;
  line("Putting the old version back");
  // The old container forgot its names when it left the network: the new one has them.
  const named = filling?.Config.Labels?.[NAMES_LABEL]?.split(",").filter(Boolean);
  const keptNames = knownNames ?? named ?? (renamed && current ? ((current.NetworkSettings.Networks?.[envNetworkName(service.environmentId)]?.Aliases ?? []) as string[]) : []);
  const oldVolume = mountOf(old);
  const unused = new Set([filling && mountOf(filling), renamed && cfg.dataVolume].filter((v): v is string => !!v && v !== oldVolume));
  // v: the unnamed volumes the image declares, never a named one.
  const step = await look(stepName(service));
  if (step) await d.getContainer(step.Id).remove({ force: true, v: true });
  if (filling) await d.getContainer(filling.Id).remove({ force: true, v: true });
  if (renamed) {
    if (current) await removeContainer(service.slug, 30, d);
    await d.getContainer(old.Id).rename({ name: service.slug });
  }
  await db.transaction(async (tx) => {
    const [row] = await tx.select({ database: schema.service.database }).from(schema.service).where(eq(schema.service.id, service.id)).for("update");
    const next = { ...row.database!, ...versionOfImage(old.Config.Image, cfg.engine) };
    if (renamed && oldVolume) {
      const [kept] = await tx
        .delete(schema.keptDatabase)
        .where(and(eq(schema.keptDatabase.volume, oldVolume), eq(schema.keptDatabase.serverId, service.serverId)))
        .returning({ owned: schema.keptDatabase.owned });
      // No row: cut off before the settings changed.
      if (kept) {
        const own = oldVolume === volumeName(service.slug, "data");
        next.dataVolume = own ? null : oldVolume;
        next.dataVolumeOwned = !own && kept.owned;
      }
    }
    await tx.update(schema.service).set({ database: next }).where(eq(schema.service.id, service.id));
  });
  if (renamed && configFile) {
    const was = await server.fs.readFile(keptFile(configFile)).catch(() => null);
    if (was !== null) await server.fs.writeFile(configFile, was, 0o644);
    await server.fs.rm(keptFile(configFile));
  }
  const c = d.getContainer(old.Id);
  await connect(service, server, c, keptNames);
  // A restart, not only a start: the published port opens again with the networks.
  await c.restart({ t: 60 });
  for (const v of unused)
    await d
      .getVolume(v)
      .remove()
      .catch((e: Error) => line(`Warning: the unfinished copy in volume ${v} was not removed: ${e.message}`));
  line("The old version runs again with all its data");
  return true;
}

/** The version setting back to what the old container runs. */
export async function keepOldSetting(service: Service, image: string) {
  const [row] = await db.select({ database: schema.service.database }).from(schema.service).where(eq(schema.service.id, service.id));
  if (row?.database)
    await db
      .update(schema.service)
      .set({ database: { ...row.database, ...versionOfImage(image, row.database.engine) } })
      .where(eq(schema.service.id, service.id));
}

/** Refuses data Serve cannot copy, and a copy while a backup or restore runs. */
export async function assertCopyable(service: Service) {
  if (service.database!.dataVolume?.startsWith("/")) throw new Error("The data is in a folder of the server. Serve upgrades data in Docker volumes only.");
  const busy = await db
    .select({ id: schema.backup.id })
    .from(schema.backup)
    .where(and(eq(schema.backup.serviceId, service.id), or(eq(schema.backup.status, "running"), eq(schema.backup.restoreStatus, "running"))));
  if (busy.length) throw new Error("A backup or restore of this database is running. Deploy again when it is done.");
}

export const mb = (n: number) => `${Math.ceil(n / 1024 / 1024).toLocaleString("en")} MB`;

/** Refuses a copy of `size` bytes that does not fit on the disk that holds `dir`. */
export async function assertSpace(s: Side, dir: string, size: number) {
  const free = Number((await run(s, `df -Pk ${q(dir)} | awk 'NR == 2 { print $4 }'`)).trim()) * 1024;
  const needed = size * 1.2 + 300 * 1024 * 1024;
  if (free < needed) throw new Error(`The copy needs ${mb(needed)} of free disk space, and the server has ${mb(free)}.`);
}

/** The new version's container on its own volume, without a network: nothing reaches it before the switch. */
export async function createFilling(
  service: Service,
  server: ServerCtx,
  plan: Pick<DatabasePlan, "image" | "env" | "cmd" | "binds" | "dataMountPath">,
  volume: string,
  serviceDir: string,
  keptNames: string[],
  opts: { name?: string; hosts?: string[]; readOnlyExtras?: boolean; container?: Partial<Docker.ContainerCreateOptions> } = {},
) {
  const spec = createSpec({
    name: opts.name ?? newName(service),
    image: plan.image,
    slug: service.slug,
    serviceId: service.id,
    kind: "upgrade",
    env: plan.env,
    cmd: plan.cmd,
    extraBinds: plan.binds.filter((b) => !b.includes(":/docker-entrypoint-initdb.d")),
    serviceDir,
    runtime: { ...service.runtime, port: null, command: null, ports: [], restartPolicy: "no", volumes: [] },
    aliases: [],
    network: "none",
  });
  const extra = service.runtime.volumes
    .filter((v) => !(v.kind === "volume" && v.source === "data" && !v.external))
    .map((v) => (opts.readOnlyExtras ? { ...v, readOnly: true } : v));
  return server.docker.createContainer({
    ...spec,
    ...opts.container,
    Labels: { ...spec.Labels, [NAMES_LABEL]: keptNames.join(",") },
    NetworkingConfig: undefined,
    HostConfig: {
      ...spec.HostConfig,
      NetworkMode: "none",
      ExtraHosts: opts.hosts?.map((h) => `${h}:127.0.0.1`),
      Dns: undefined,
      DnsSearch: undefined,
      DnsOptions: undefined,
      Binds: [`${volume}:${plan.dataMountPath}`, ...mountBinds(service.slug, extra, serviceDir), ...(spec.HostConfig?.Binds ?? [])],
    },
  });
}

/** The new version (stopped, with everything copied) takes the old one's place; the old volume becomes kept data. */
export async function switchOver(service: Service, server: ServerCtx, old: Docker.Container, oldImage: string, fresh: Docker.Container, volume: string, line: (s: string) => void) {
  const cfg = service.database!;
  await old.rename({ name: oldName(service) });
  const oldVolume = cfg.dataVolume || volumeName(service.slug, "data");
  const [project] = await db.select({ organizationId: schema.project.organizationId }).from(schema.project).where(eq(schema.project.id, service.projectId));
  const was = versionOfImage(oldImage, cfg.engine);
  const next = await db.transaction(async (tx) => {
    await tx.insert(schema.keptDatabase).values({
      id: newId(),
      organizationId: project.organizationId,
      serverId: service.serverId,
      name: service.name,
      engine: cfg.engine,
      version: "version" in was ? was.version : cfg.version,
      image: was.image ?? null,
      username: cfg.username,
      password: cfg.password,
      database: cfg.database,
      volume: oldVolume,
      owned: !cfg.dataVolume || !!cfg.dataVolumeOwned,
      dataMountPath: cfg.dataMountPath ?? null,
      pgdata: cfg.pgdata ?? null,
      projectId: service.projectId,
      environmentId: service.environmentId,
    });
    const [row] = await tx.select({ database: schema.service.database }).from(schema.service).where(eq(schema.service.id, service.id)).for("update");
    const database = { ...row.database!, dataVolume: volume, dataVolumeOwned: true };
    await tx.update(schema.service).set({ database }).where(eq(schema.service.id, service.id));
    return database;
  });
  await fresh.remove({ v: true });
  return {
    database: { ...cfg, dataVolume: next.dataVolume, dataVolumeOwned: true },
    finish: async () => {
      await removeContainer(oldName(service), 0, server.docker);
      line(`The old data stays in volume ${oldVolume}. Delete it on the project page when you do not need it any more.`);
    },
  };
}

/** A failed upgrade: the old version runs again and is what the settings say. */
export async function giveUp(service: Service, server: ServerCtx, oldImage: string, line: (s: string) => void, keptNames: string[]) {
  await undoUpgrade(service.id, server, line, keptNames).catch((e: Error) => line(`Warning: the old version was not put back: ${e.message}. Its data is untouched.`));
  // Failed before there was anything to undo: only the version setting goes back.
  await keepOldSetting(service, oldImage);
}

/**
 * Called before a deploy replaces a PostgreSQL container. When the new image is a later major
 * version than the data, copies the data and returns the settings to start with; null when there is
 * nothing to do. `finish` removes the old container once the new one is up.
 */
export async function upgradePgData(
  service: Service,
  server: ServerCtx,
  plan: DatabasePlan,
  serviceDir: string,
  log: { step: (s: string) => void; line: (s: string) => void },
  signal?: AbortSignal,
  keptNames: string[] = [],
) {
  const cfg = service.database!;
  const d = server.docker;
  const info = await d
    .getContainer(service.slug)
    .inspect()
    .catch(() => null);
  if (!info || info.Config.Labels?.[LABEL.service] !== service.id) return null;
  const old = d.getContainer(info.Id);
  const to = Number.parseInt(envOf(await d.getImage(plan.image).inspect(), "PG_MAJOR") ?? "", 10);
  const from = await dataMajor(old, envOf(info, "PGDATA") ?? plan.env.PGDATA);
  if (!to || !from || to === from) return null;
  if (to < from) {
    await keepOldSetting(service, info.Config.Image);
    throw new Error(`The data is from PostgreSQL ${from}, and PostgreSQL ${to} cannot open it. Nothing was changed: the database stays on ${from}.`);
  }

  log.step(`Upgrading the data from PostgreSQL ${from} to ${to}`);
  const side = (c: Docker.Container): Side => ({
    c,
    env: [`PGPASSWORD=${plan.creds.password}`, `PGUSER=${cfg.username}`, "PGOPTIONS=-c synchronous_commit=off"],
    password: plan.creds.password,
    signal,
  });
  const a = side(old);
  try {
    await assertCopyable(service);
    if (!info.State.Running) await old.start();
    await waitReady(a, `PostgreSQL ${from}`);

    const databases = linesOf(await query(a, "postgres", "SELECT datname FROM pg_database WHERE NOT datistemplate"));
    const extensions = new Set<string>();
    for (const name of databases) for (const e of linesOf(await query(a, name, "SELECT extname FROM pg_extension"))) extensions.add(e);
    if (extensions.has("timescaledb")) throw new Error("This database uses TimescaleDB, which has its own upgrade steps. Serve cannot upgrade it.");
    const logical = await query(a, "postgres", "SELECT (SELECT count(*) FROM pg_replication_slots WHERE slot_type = 'logical') + (SELECT count(*) FROM pg_subscription)");
    if (logical !== "0") throw new Error("This database uses logical replication, which a copy would break. Remove its slots and subscriptions first.");
    const size = Number(await query(a, "postgres", "SELECT sum(pg_database_size(oid)) FROM pg_database"));
    await assertSpace(a, envOf(info, "PGDATA") ?? plan.env.PGDATA, size);

    // The new version, empty, with the database's own settings: one it cannot start with shows now.
    const volume = volumeName(service.slug, `data-v${to}-${crypto.randomBytes(3).toString("hex")}`);
    // The databases come with the copy.
    const fresh = await createFilling(service, server, { ...plan, env: { ...plan.env, POSTGRES_DB: "postgres" } }, volume, serviceDir, keptNames);
    const b = side(fresh);
    await fresh.start();
    await waitReady(b, `PostgreSQL ${to}`);
    const available = new Set(linesOf(await query(b, "postgres", "SELECT name FROM pg_available_extensions")));
    const missing = [...extensions].filter((e) => !available.has(e));
    if (missing.length)
      throw new Error(
        `${plan.image} does not have the extension${missing.length > 1 ? "s" : ""} ${missing.join(", ")}. Choose an image that has ${missing.length > 1 ? "them" : "it"}.`,
      );

    log.step(`Copying ${mb(size)} (the database is offline until this is done)`);
    for (const name of Object.keys(info.NetworkSettings.Networks ?? {})) await d.getNetwork(name).disconnect({ Container: old.id, Force: true });
    await query(a, "postgres", "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity WHERE pid <> pg_backend_pid() AND backend_type = 'client backend'");
    // The admin exists in the new version already; the dump sets its password and rights.
    const role = `CREATE ROLE "${cfg.username.replaceAll('"', '""')}";`.replace(/[\\/.*[\]^$]/g, "\\$&");
    const pipe = new PassThrough({ highWaterMark: 1024 * 1024 });
    const failures: Error[] = [];
    const dumping = run(a, "pg_dumpall --quote-all-identifiers", undefined, (output) => pipeline(output, pipe)).catch((e: Error) => {
      failures.push(e instanceof CommandError ? new CommandError(`The data could not be read: ${e.message}`) : e);
      pipe.destroy(e);
    });
    const loading = run(b, `LC_ALL=C sed -e '1,/^\\\\connect /{' -e ${q(`/^${role}$/d`)} -e '}' | psql -X -q -v ON_ERROR_STOP=1 -d postgres -o /dev/null`, pipe).catch(
      (e: Error) => {
        failures.push(e instanceof CommandError ? new CommandError(`PostgreSQL ${to} did not take the data: ${e.message}`) : e);
        pipe.destroy(e);
      },
    );
    await Promise.all([dumping, loading]);
    signal?.throwIfAborted();
    if (failures.length) throw failures.find((e) => e instanceof CommandError) ?? failures[0];

    // Settings kept with the data: ALTER SYSTEM's, and who may connect. Not a replica's connection.
    const [oldDir, newDir] = [envOf(info, "PGDATA") ?? plan.env.PGDATA, plan.env.PGDATA];
    const auto = linesOf(await run(a, `cat ${q(`${oldDir}/postgresql.auto.conf`)}`)).filter((l) => !/^\s*(#|primary_|recovery_|restore_command)/.test(l));
    const hba = await run(a, `cat ${q(`${oldDir}/pg_hba.conf`)}`);
    const write = (text: string, target: string) =>
      run(
        b,
        `cat ${target}`,
        (async function* () {
          yield Buffer.from(text);
        })(),
      );
    if (auto.length) await write(`${auto.join("\n")}\n`, `>> ${q(`${newDir}/postgresql.auto.conf`)}`);
    await write(hba, `> ${q(`${newDir}/pg_hba.conf`)}`);
    const names = async (s: Side, dir: string) => new Set(linesOf(await run(s, `sed -n 's/^\\([a-z_.]*\\) *=.*/\\1/p' ${q(`${dir}/postgresql.conf`)}`)));
    const known = await names(b, newDir);
    const edited = [...(await names(a, oldDir))].filter((n) => !known.has(n));
    if (edited.length) log.line(`Note: postgresql.conf in the old data also sets ${edited.join(", ")}. Add them under Configuration if you need them.`);

    log.step("Checking the copy");
    await fresh.restart({ t: 120 });
    await waitReady(b, `PostgreSQL ${to}`);
    const [before, after] = await Promise.all([inventory(a), inventory(b)]);
    const difference = inventoryDifference(before.text, after.text);
    if (difference) throw new Error(`The copy is not the same as the original (${difference}).`);
    log.line(
      `Both versions hold the same: ${before.databases} database${before.databases === 1 ? "" : "s"}, ${before.tables} table${before.tables === 1 ? "" : "s"}, ${before.rows.toLocaleString("en")} row${before.rows === 1 ? "" : "s"}`,
    );
    await run(b, "vacuumdb --all --analyze-only -q");
    signal?.throwIfAborted();

    log.step(`Switching to PostgreSQL ${to}`);
    await fresh.stop({ t: 120 });
    await old.stop({ t: 120 });
    return await switchOver(service, server, old, info.Config.Image, fresh, volume, log.line);
  } catch (error) {
    await giveUp(service, server, info.Config.Image, log.line, keptNames);
    throw error;
  }
}
