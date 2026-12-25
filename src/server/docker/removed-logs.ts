import { and, desc, eq, notInArray } from "drizzle-orm";
import type Docker from "dockerode";
import { PassThrough } from "node:stream";
import { newId } from "@/server/id";
import { LABEL, demuxDockerBuffer } from "./client";

/**
 * Docker deletes a container's logs with the container. Serve keeps the last part of them, so the
 * output of the version a deploy replaced (or of one that failed to start) can still be read.
 */

const TAIL_LINES = 2000;
const MAX_BYTES = 512 * 1024;
/** Removed containers kept per service; older ones go when a new one is saved. */
const KEEP_PER_SERVICE = 50;
/** Containers of a service that ran its own process. Helpers and one-off commands log elsewhere. */
const KEPT_KINDS = ["app", "database", "pooler", "compose"];

export type RemovedContainerInfo = {
  containerId: string;
  serviceId: string;
  deploymentId: string | null;
  name: string;
  image: string;
  /** Null while it still ran when Serve removed it; otherwise the code it had ended with. */
  exitCode: number | null;
  oomKilled: boolean;
  startedAt: Date;
};

type Inspect = Pick<Docker.ContainerInspectInfo, "Id" | "Name"> & {
  Config: { Image: string; Tty?: boolean; Labels?: Record<string, string> };
  State: { Running: boolean; Restarting: boolean; ExitCode: number; OOMKilled: boolean; StartedAt: string };
};

/** What to remember of a container about to go, or null for one whose logs are not kept. */
export function describeContainer(info: Inspect): RemovedContainerInfo | null {
  const labels = info.Config.Labels ?? {};
  const serviceId = labels[LABEL.service];
  const kind = labels[LABEL.kind] ?? "";
  if (!serviceId || !(KEPT_KINDS.includes(kind) || kind.startsWith("replica")) || labels["com.docker.compose.oneoff"] === "True") return null;
  const startedAt = new Date(info.State.StartedAt);
  // Docker's zero time (year 1): it never started, so it wrote nothing.
  if (!(startedAt.getTime() > 0)) return null;
  // Docker calls a container that waits between two crashes "running" as well.
  const ended = !info.State.Running || info.State.Restarting;
  return {
    containerId: info.Id,
    serviceId,
    deploymentId: labels[LABEL.deployment] ?? null,
    name: info.Name.replace(/^\//, ""),
    image: info.Config.Image,
    exitCode: ended ? info.State.ExitCode : null,
    oomKilled: ended && info.State.OOMKilled,
    startedAt,
  };
}

/** The end of a log that fits the limit, starting at a whole line. Postgres text cannot hold NUL. */
export function trimLog(text: string, maxBytes = MAX_BYTES) {
  const clean = text.replaceAll("\0", "");
  const buf = Buffer.from(clean, "utf8");
  if (buf.length <= maxBytes) return clean;
  const end = buf.subarray(buf.length - maxBytes);
  const newline = end.indexOf(10);
  return end.subarray(newline >= 0 && newline < end.length - 1 ? newline + 1 : 0).toString("utf8");
}

/** Never let a slow Docker hold up a deploy for the sake of old logs. */
function within<T>(ms: number, work: Promise<T>): Promise<T | null> {
  let timer: NodeJS.Timeout | undefined;
  return Promise.race([
    work.catch(() => null),
    new Promise<null>((resolve) => {
      timer = setTimeout(() => resolve(null), ms);
    }),
  ]).finally(() => clearTimeout(timer));
}

/** Looks at a container before it is stopped: afterwards every exit code is the stop's own. */
export async function beforeRemove(container: Docker.Container) {
  return within(5000, (async () => describeContainer((await container.inspect()) as unknown as Inspect))());
}

/** The last lines of a stopped container that is about to be removed. */
export async function readTail(container: Docker.Container) {
  return within(10_000, (async () => demuxDockerBuffer((await container.logs({ stdout: true, stderr: true, tail: TAIL_LINES, timestamps: true })) as unknown as Buffer))());
}

export async function saveRemoved(info: RemovedContainerInfo, logs: string) {
  const { db, schema } = await import("@/server/db");
  const t = schema.removedContainer;
  // A deleted service takes its logs with it.
  const [service] = await db.select({ id: schema.service.id }).from(schema.service).where(eq(schema.service.id, info.serviceId));
  if (!service) return;
  await db
    .insert(t)
    .values({ id: newId(), ...info, logs: trimLog(logs) })
    .onConflictDoNothing();
  const newest = db.select({ id: t.id }).from(t).where(eq(t.serviceId, info.serviceId)).orderBy(desc(t.removedAt)).limit(KEEP_PER_SERVICE);
  await db.delete(t).where(and(eq(t.serviceId, info.serviceId), notInArray(t.id, newest)));
}

/**
 * Runs something that may remove a compose stack's containers (compose removes them itself, so
 * their logs cannot be read right before). Follows their logs meanwhile and keeps those of the
 * containers that are gone afterwards.
 */
export async function keepingStackLogs<T>(d: Docker, project: string, run: () => Promise<T>): Promise<T> {
  const followed = (await within(10_000, followStack(d, project))) ?? [];
  try {
    return await run();
  } finally {
    await Promise.all(
      followed.map(async (f) => {
        const gone = await within(
          5000,
          f.container.inspect().then(
            () => false,
            (e: { statusCode?: number }) => e.statusCode === 404,
          ),
        );
        if (gone) {
          await within(2000, f.ended);
          await saveRemoved(f.info, f.text()).catch(() => {});
        }
        f.stop();
      }),
    );
  }
}

async function followStack(d: Docker, project: string) {
  const list = await d.listContainers({ all: true, filters: { label: [`com.docker.compose.project=${project}`] } });
  const all = await Promise.all(list.map((c) => follow(d, c.Id).catch(() => null)));
  return all.filter((f) => f !== null);
}

async function follow(d: Docker, id: string) {
  const container = d.getContainer(id);
  const inspect = (await container.inspect()) as unknown as Inspect;
  const info = describeContainer(inspect);
  if (!info) return null;
  const raw = (await container.logs({ follow: true, stdout: true, stderr: true, tail: TAIL_LINES, timestamps: true })) as unknown as NodeJS.ReadableStream;
  const out = new PassThrough();
  let chunks: Buffer[] = [];
  let size = 0;
  out.on("data", (chunk: Buffer) => {
    chunks.push(chunk);
    size += chunk.length;
    // A stack that logs a lot during a long build: only the end is kept.
    if (size > MAX_BYTES * 4) {
      const end = Buffer.concat(chunks).subarray(-MAX_BYTES * 2);
      chunks = [end];
      size = end.length;
    }
  });
  const ended = new Promise<void>((resolve) => {
    raw.on("end", resolve);
    raw.on("close", resolve);
    raw.on("error", () => resolve());
  });
  if (inspect.Config.Tty) raw.pipe(out);
  else d.modem.demuxStream(raw, out, out);
  return { container, info, ended, text: () => Buffer.concat(chunks).toString("utf8"), stop: () => (raw as unknown as { destroy?: () => void }).destroy?.() };
}
