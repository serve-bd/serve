import path from "node:path";
import { and, desc, eq, inArray, isNull, lt, notInArray, or, sql as dsql } from "drizzle-orm";
import { countFindings, type Finding, newSerious, parseFindings } from "@/lib/image-scan";
import { stripAnsi } from "@/lib/ansi";
import { db, schema } from "@/server/db";
import { imageExists, LABEL, listServiceContainers, pullImage } from "@/server/docker/client";
import { newId } from "@/server/id";
import { notify } from "@/server/notify";
import { enqueue } from "@/server/queue";
import { getServer, type ServerCtx } from "@/server/servers/context";
import { sh } from "@/server/servers/ssh";

/*
 * Image security scan: Grype compares the packages in the images a service runs with a list of
 * known holes. Opt-in per server, because the list is a 250 MB download that takes 4 GB of disk.
 *
 * The scanner reads files strangers put in an image, and is itself code from outside: it gets the
 * image as a file, never the Docker socket, and has no network while it scans. Its image is pinned
 * by digest, so a tag that is replaced later never runs here.
 */

const GRYPE = "anchore/grype:v0.124.0@sha256:4a04a5aa499cf7b31034a7a64adc098d642ab35b76535db878503dfacf8e9a77";
const SCAN_EVERY_MS = 7 * 86400_000;
/** Room for the list while a new copy replaces the old one. */
const LIST_BYTES = 9e9;
const GB = 1e9;

const TEMPLATE = `{{- range .Matches }}{{ dict "id" .Vulnerability.ID "sev" .Vulnerability.Severity "pkg" .Artifact.Name "ver" .Artifact.Version "type" .Artifact.Type "state" .Vulnerability.Fix.State "fix" .Vulnerability.Fix.Versions "url" .Vulnerability.DataSource | toJson }}
{{ end }}`;

const scanDir = (ctx: ServerCtx) => path.posix.join(ctx.paths.root, "image-scan");

type RunningImage = { composeService: string; ref: string; imageId: string };

/** The images the service's containers run now: one for an app or a database, one per service of a stack. */
async function runningImages(service: typeof schema.service.$inferSelect, ctx: ServerCtx): Promise<RunningImage[]> {
  const out = new Map<string, RunningImage>();
  for (const c of await listServiceContainers(service.id, false, ctx.docker)) {
    if (service.type === "app" && c.Labels[LABEL.deployment] !== service.currentDeploymentId) continue;
    // A database's pooler and replicas are not what the user picked; the database's own image is.
    if (service.type === "database" && c.Labels[LABEL.kind] !== "database") continue;
    const composeService = service.type === "compose" ? (c.Labels["com.docker.compose.service"] ?? "") : "";
    out.set(composeService, { composeService, ref: c.Image, imageId: c.ImageID });
  }
  return [...out.values()];
}

async function freeBytes(ctx: ServerCtx, dir: string) {
  const res = await ctx.exec(`df -Pk ${sh(dir)} | tail -1 | awk '{print $4}'`, { timeoutMs: 30_000 });
  const kb = Number(res.stdout.trim());
  return res.code === 0 && kb > 0 ? kb * 1024 : null;
}

async function needRoom(ctx: ServerCtx, dir: string, bytes: number, what: string) {
  const free = await freeBytes(ctx, dir);
  if (free !== null && free < bytes) throw new Error(`${ctx.name} has ${(free / GB).toFixed(1)} GB free. ${what} needs ${(bytes / GB).toFixed(1)} GB.`);
}

/** Runs the scanner with only `mounts` and whatever `flags` allow; it can never reach Docker. */
async function grype(ctx: ServerCtx, flags: string[], args: string[], timeoutMs: number) {
  const name = `serve-image-scan-${newId().slice(0, 8)}`;
  const dir = scanDir(ctx);
  const env = { HOME: "/scan", TMPDIR: "/scan", GRYPE_DB_CACHE_DIR: "/db", GRYPE_DB_AUTO_UPDATE: "false", GRYPE_DB_VALIDATE_AGE: "false", GRYPE_CHECK_FOR_APP_UPDATE: "false" };
  const command = [
    `docker run --rm --name ${name} --label ${LABEL.managed}=true --label ${LABEL.kind}=image-scan`,
    '--user "$(id -u):$(id -g)" --read-only --cap-drop ALL --security-opt no-new-privileges --memory 2g --cpus 1 --pids-limit 256',
    ...Object.entries(env).map(([k, v]) => `-e ${k}=${v}`),
    `-v ${sh(`${dir}/db`)}:/db`,
    ...flags,
    GRYPE,
    ...args,
  ].join(" ");
  try {
    return await ctx.exec(command, { timeoutMs });
  } finally {
    // Killing the command line at the time limit leaves the container running.
    await ctx.docker
      .getContainer(name)
      .remove({ force: true })
      .catch(() => {});
  }
}

/** The scanner and today's list of holes on the server. A failed refresh keeps the list from before. */
async function prepare(ctx: ServerCtx) {
  const dir = scanDir(ctx);
  // Removed with Serve's cleanup when unused for a day: small enough to fetch again.
  if (!(await imageExists(GRYPE, ctx.docker))) await pullImage(GRYPE, undefined, null, ctx.docker);
  await ctx.fs.mkdir(`${dir}/db`);
  await ctx.fs.mkdir(`${dir}/jobs`);
  // Files of a scan the worker was restarted in; one scan runs per server at a time.
  for (const left of await ctx.fs.readdir(`${dir}/jobs`).catch(() => [])) await ctx.fs.rm(`${dir}/jobs/${left}`).catch(() => {});
  const stamp = await ctx.fs.stat(`${dir}/updated`);
  if (stamp && Date.now() - stamp.mtime.getTime() < 86400_000) return;
  let problem: string;
  try {
    await needRoom(ctx, dir, LIST_BYTES, "Updating the list of known holes");
    const work = `${dir}/jobs/update`;
    await ctx.fs.mkdir(work);
    const res = await grype(ctx, [`-v ${sh(work)}:/scan`], ["db", "update"], 30 * 60_000);
    await ctx.fs.rm(work).catch(() => {});
    if (res.code === 0) return void (await ctx.fs.writeFile(`${dir}/updated`, new Date().toISOString()));
    problem = `The list of known holes could not be downloaded: ${lastLine(res.stderr)}`;
  } catch (e) {
    problem = (e as Error).message;
  }
  if (!stamp) throw new Error(problem);
}

const lastLine = (text: string) => stripAnsi(text).trim().split("\n").at(-1)?.slice(0, 300) || "no message";

async function scanImage(ctx: ServerCtx, imageId: string): Promise<Finding[]> {
  const work = `${scanDir(ctx)}/jobs/${newId()}`;
  const info = await ctx.docker.getImage(imageId).inspect();
  // The saved image, and its layers unpacked next to it.
  await needRoom(ctx, scanDir(ctx), info.Size * 3 + GB / 2, "Scanning this image");
  await ctx.fs.mkdir(work);
  try {
    await ctx.fs.writeFile(`${work}/out.tmpl`, TEMPLATE);
    const saved = await ctx.exec(`docker save -o ${sh(`${work}/image.tar`)} ${sh(imageId)}`, { timeoutMs: 20 * 60_000 });
    if (saved.code !== 0) throw new Error(`The image could not be read: ${lastLine(saved.stderr)}`);
    const res = await grype(ctx, ["--network none", `-v ${sh(work)}:/scan`], ["docker-archive:/scan/image.tar", "-o", "template", "-t", "/scan/out.tmpl"], 30 * 60_000);
    if (res.code !== 0) {
      // Maybe the list is damaged: the next scan checks it and downloads what is missing.
      await ctx.fs.rm(`${scanDir(ctx)}/updated`).catch(() => {});
      throw new Error(res.code === 137 ? "The scanner ran out of memory or time." : `The scanner failed: ${lastLine(res.stderr)}`);
    }
    return parseFindings(res.stdout);
  } finally {
    await ctx.fs.rm(work).catch(() => {});
  }
}

const t = schema.imageScan;

/** Scans what the service runs now and keeps the result; a failure keeps the last result next to its reason. */
export async function scanService(serviceId: string) {
  const [service] = await db.select().from(schema.service).where(eq(schema.service.id, serviceId));
  if (!service) return;
  const ctx = await getServer(service.serverId);
  if (!ctx.row.imageScan) return;
  const images = await runningImages(service, ctx);
  // Stopped: what it ran last stays on the page.
  if (!images.length) return;
  await db.delete(t).where(
    and(
      eq(t.serviceId, serviceId),
      notInArray(
        t.composeService,
        images.map((i) => i.composeService),
      ),
    ),
  );
  let blocked: string | null = null;
  try {
    await prepare(ctx);
  } catch (e) {
    blocked = (e as Error).message;
  }
  const before = new Map((await db.select().from(t).where(eq(t.serviceId, serviceId))).map((r) => [r.composeService, r]));
  const fresh: { image: RunningImage; found: Finding[] }[] = [];
  const results = new Map<string, Finding[]>();
  for (const image of images) {
    const now = new Date();
    const base = { serviceId, composeService: image.composeService, triedAt: now };
    try {
      if (blocked) throw new Error(blocked);
      const findings = results.get(image.imageId) ?? (await scanImage(ctx, image.imageId));
      results.set(image.imageId, findings);
      const values = { ...base, ref: image.ref, imageId: image.imageId, scannedAt: now, findings, counts: countFindings(findings), error: null };
      await db
        .insert(t)
        .values({ id: newId(), ...values })
        .onConflictDoUpdate({ target: [t.serviceId, t.composeService], set: values });
      const news = newSerious(before.get(image.composeService)?.findings ?? null, findings);
      if (news.length) fresh.push({ image, found: news });
    } catch (e) {
      const error = (e as Error).message;
      await db
        .insert(t)
        .values({ id: newId(), ...base, ref: image.ref, imageId: image.imageId, error })
        .onConflictDoUpdate({ target: [t.serviceId, t.composeService], set: { triedAt: now, error } });
    }
  }
  if (fresh.length) await notifyFound(service, fresh);
}

async function notifyFound(service: typeof schema.service.$inferSelect, fresh: { image: RunningImage; found: Finding[] }[]) {
  const [project] = await db.select({ organizationId: schema.project.organizationId }).from(schema.project).where(eq(schema.project.id, service.projectId));
  if (!project) return;
  const total = fresh.reduce((n, f) => n + f.found.length, 0);
  const lines = fresh.flatMap(({ image, found }) => [
    ...(image.composeService ? [`${image.composeService}:`] : []),
    ...found.slice(0, 5).map((f) => `${f.id} (${f.severity}) in ${f.package} ${f.version}, fixed in ${f.fixedIn[0]}`),
    ...(found.length > 5 ? [`and ${found.length - 5} more`] : []),
  ]);
  await notify(project.organizationId, "service.vulnerable", {
    ok: false,
    title: `${total} serious security ${total === 1 ? "hole" : "holes"} with a fix in ${service.name}`,
    body: lines.join("\n"),
    url: `/projects/${service.projectId}/services/${service.id}/security`,
    serviceId: service.id,
  });
}

/** Queues a scan, one at a time per server; one already waiting for the service is enough. */
export async function queueScan(serviceId: string) {
  const [row] = await db
    .select({ serverId: schema.service.serverId, on: schema.server.imageScan })
    .from(schema.service)
    .innerJoin(schema.server, eq(schema.server.id, schema.service.serverId))
    .where(eq(schema.service.id, serviceId));
  if (!row?.on) return false;
  if (!(await scanState(serviceId, ["pending"]))) await enqueue("image.scan", { serviceId }, { concurrencyKey: `image-scan:${row.serverId}` });
  return true;
}

/** Whether a scan of the service waits or runs. */
export async function scanState(serviceId: string, statuses: ("pending" | "running")[] = ["pending", "running"]) {
  const [job] = await db
    .select({ status: schema.job.status })
    .from(schema.job)
    .where(and(eq(schema.job.type, "image.scan"), inArray(schema.job.status, statuses), dsql`${schema.job.payload}->>'serviceId' = ${serviceId}`))
    .orderBy(desc(schema.job.status))
    .limit(1);
  return (job?.status as "pending" | "running" | undefined) ?? null;
}

/** The page's and the API's view of the last scan. */
export async function scanView(serviceId: string) {
  const [rows, state] = await Promise.all([scansOf(serviceId), scanState(serviceId)]);
  return {
    state,
    images: rows.map((r) => ({
      composeService: r.composeService || null,
      image: r.ref,
      scannedAt: r.scannedAt?.toISOString() ?? null,
      error: r.error,
      counts: r.counts,
      findings: r.findings,
    })),
  };
}

export type ScanView = Awaited<ReturnType<typeof scanView>>;

function scansOf(serviceId: string) {
  return db.select().from(t).where(eq(t.serviceId, serviceId)).orderBy(t.composeService);
}

/** The worker's hourly round: running services whose last scan is a week old, and those never scanned. */
export async function scheduleScans() {
  const old = new Date(Date.now() - SCAN_EVERY_MS);
  const due = await db
    .selectDistinct({ id: schema.service.id })
    .from(schema.service)
    .innerJoin(schema.server, eq(schema.server.id, schema.service.serverId))
    .leftJoin(t, eq(t.serviceId, schema.service.id))
    .where(
      and(
        eq(schema.server.imageScan, true),
        eq(schema.server.status, "ready"),
        eq(schema.service.status, "running"),
        isNull(schema.service.parentServiceId),
        or(isNull(t.id), lt(t.triedAt, old)),
      ),
    );
  for (const s of due) await queueScan(s.id);
}

/** Scanning turned off: the list and the results go; the scanner's image goes with the next cleanup. */
export async function removeScanner(ctx: ServerCtx) {
  await db.delete(t).where(inArray(t.serviceId, db.select({ id: schema.service.id }).from(schema.service).where(eq(schema.service.serverId, ctx.id))));
  await ctx.fs.rm(scanDir(ctx));
}
