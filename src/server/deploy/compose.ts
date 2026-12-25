import { keepingStackLogs } from "@/server/docker/removed-logs";
import { createHash } from "node:crypto";
import fs from "node:fs/promises";
import path from "node:path";
import YAML from "yaml";
import type Docker from "dockerode";
import { docker, LABEL } from "@/server/docker/client";
import { run } from "@/server/process";
import type { ServerCtx } from "@/server/servers/context";
import type { ComposePort } from "@/server/services/types";
import type { ComposeSnapshot, ComposeSnapshotImage } from "@/server/db/schema";
import { sh } from "@/server/servers/ssh";
import { composeAlias } from "@/server/proxy/names";
import { replaceFile } from "./files";

type ComposeFile = {
  services?: Record<string, ComposeService>;
  networks?: Record<string, unknown>;
  [key: string]: unknown;
};

type ComposeService = {
  networks?: string[] | Record<string, { aliases?: string[] } | null>;
  labels?: string[] | Record<string, string>;
  network_mode?: string;
  [key: string]: unknown;
};

export function parseCompose(content: string): ComposeFile {
  const doc = YAML.parse(content) as ComposeFile | null;
  if (!doc || typeof doc !== "object" || !doc.services || typeof doc.services !== "object") {
    throw new Error("The compose file has no services.");
  }
  return doc;
}

/**
 * The service a stack's own name leads to on the environment network: the one with the stack's
 * main domain, else the first in the file. The others answer only as <slug>-<service>.
 */
export function stackMainService(content: string, primaryComposeService?: string | null): string | null {
  const names = composeServiceNames(content);
  return primaryComposeService && names.includes(primaryComposeService) ? primaryComposeService : (names[0] ?? null);
}

export function composeServiceNames(content: string): string[] {
  try {
    return Object.keys(parseCompose(content).services ?? {});
  } catch {
    return [];
  }
}

/** Ports each compose service exposes (best effort, used for domain suggestions). */
export function composeServicePorts(content: string): Record<string, number[]> {
  const out: Record<string, number[]> = {};
  try {
    const doc = parseCompose(content);
    for (const [name, svc] of Object.entries(doc.services ?? {})) {
      const ports = new Set<number>();
      for (const p of [...((svc.expose as unknown[]) ?? []), ...((svc.ports as unknown[]) ?? [])]) {
        const str = typeof p === "object" && p ? String((p as { target?: number }).target ?? "") : String(p);
        const container = str.split(":").pop()?.split("/")[0];
        if (container && /^\d+$/.test(container)) ports.add(Number(container));
      }
      out[name] = [...ports];
    }
  } catch {
    // ignore
  }
  return out;
}

/**
 * Serve's labels, dashboard ports and subnet for a stack. The environment network is not declared
 * here: compose would give it the bare service names too (see joinEnvNetwork). Isolated stacks get
 * the `<slug>-<service>` alias on their own network, where the proxy joins.
 */
export function transformCompose(content: string, slug: string, serviceId: string, subnet?: string | null, extraPorts: ComposePort[] = [], isolated = false): string {
  const doc = parseCompose(content);
  // Jobs other services wait to finish (migrations, seeds): they run once, so they keep Docker's "no".
  const oneShot = new Set<string>();
  for (const svc of Object.values(doc.services ?? {})) {
    const deps = svc.depends_on;
    if (deps && typeof deps === "object" && !Array.isArray(deps))
      for (const [dep, cond] of Object.entries(deps as Record<string, { condition?: string } | null>)) if (cond?.condition === "service_completed_successfully") oneShot.add(dep);
  }
  for (const [name, svc] of Object.entries(doc.services ?? {})) {
    // Back after a reboot or a crash, like an app's containers, unless the file says otherwise.
    if (svc.restart === undefined && !(svc.deploy as { restart_policy?: unknown } | undefined)?.restart_policy && !oneShot.has(name)) svc.restart = "unless-stopped";
    // Ports published from the dashboard (Domains & ports).
    const mine = extraPorts.filter((p) => p.service === name);
    if (mine.length) {
      const existing = Array.isArray(svc.ports) ? (svc.ports as unknown[]) : [];
      svc.ports = [
        ...existing,
        ...mine.map((p) => ({
          target: p.container,
          published: String(p.host),
          protocol: p.protocol,
          mode: "host",
          ...(p.bindAddress && p.bindAddress !== "0.0.0.0" ? { host_ip: p.bindAddress } : {}),
        })),
      ];
    }
    // Labels for every service, also one on another network mode: Serve finds its containers by them.
    const labels = { [LABEL.managed]: "true", [LABEL.service]: serviceId, [LABEL.slug]: slug, [LABEL.kind]: "compose" };
    if (Array.isArray(svc.labels)) {
      svc.labels = [...svc.labels, ...Object.entries(labels).map(([k, v]) => `${k}=${v}`)];
    } else {
      svc.labels = { ...(svc.labels ?? {}), ...labels };
    }
    if (svc.network_mode) continue;
    if (isolated) {
      if (Array.isArray(svc.networks)) {
        const nets: Record<string, { aliases?: string[] } | null> = {};
        for (const n of svc.networks) nets[n] = null;
        svc.networks = nets;
      }
      const nets = (svc.networks as Record<string, { aliases?: string[] } | null>) ?? { default: null };
      if (!Object.keys(nets).length) nets.default = null;
      // Only the stack's own network, where the proxy joins too; the alias keeps proxy names unique.
      const own = nets.default ?? {};
      nets.default = { ...own, aliases: [...new Set([...(own.aliases ?? []), composeAlias(slug, name)])] };
      svc.networks = nets;
    }
  }
  doc.networks = { ...(doc.networks ?? {}) };
  const nets = doc.networks as Record<string, Record<string, unknown> | null>;
  // Use a Serve-assigned subnet so stacks never exhaust Docker's default address pools.
  if (subnet && !nets.default) nets.default = { ipam: { config: [{ subnet }] } };
  // Marks the stack network the proxy must join (also after the proxy is recreated).
  if (isolated) nets.default = { ...(nets.default ?? {}), labels: { ...((nets.default?.labels as Record<string, string>) ?? {}), [STACK_NETWORK_LABEL]: serviceId } };
  // YAML 1.1 rules: text Docker Compose would read as a date or a boolean (2099-01-01T00:00:00Z,
  // yes, on) stays quoted, so it reaches the container as written.
  return YAML.stringify(doc, { version: "1.1" });
}

/** Pick the lowest free 10.210-10.219.x.0/24 subnet not used by other stacks or networks. */
export async function allocateSubnet(taken: string[], server?: Pick<ServerCtx, "docker">): Promise<string> {
  const d = server?.docker ?? (await import("@/server/docker/client")).docker;
  const used = new Set(taken);
  try {
    for (const n of await d.listNetworks()) {
      for (const c of n.IPAM?.Config ?? []) if (c.Subnet) used.add(c.Subnet);
    }
  } catch {
    // ignore
  }
  for (let a = 210; a < 220; a++) {
    for (let b = 0; b < 256; b++) {
      const subnet = `10.${a}.${b}.0/24`;
      if (!used.has(subnet)) return subnet;
    }
  }
  throw new Error("No free private subnet left for this stack.");
}

/** A compose env file whose values compose reads back exactly, never interpolating them. */
export function envFile(vars: Record<string, string>) {
  return (
    Object.entries(vars)
      .map(([k, v]) => `${k}=${envValue(v)}`)
      .join("\n") + "\n"
  );
}

/**
 * Single quotes keep a value literal in compose env files but cannot hold a quote. Double quotes
 * can, with \\, \", \$ and line breaks escaped so nothing is interpolated.
 */
function envValue(v: string) {
  if (!v.includes("'")) return `'${v}'`;
  return `"${v
    .replace(/[\\"$]/g, "\\$&")
    .replace(/\n/g, "\\n")
    .replace(/\r/g, "\\r")}"`;
}

export type ComposeRun = {
  projectName: string;
  /** Directory the compose file lives in (relative paths resolve from here). */
  dir: string;
  file: string;
  vars: Record<string, string>;
  log: (line: string) => void;
  signal?: AbortSignal;
  redact?: string[];
  /**
   * Target server. For a remote server `dir` is the path ON that server; the
   * caller uploads the project there and compose runs through SSH.
   */
  server?: ServerCtx;
  /** The environment network the stack's services join (not for isolated stacks). */
  envNetwork?: string;
  /** Pull every image again (an image update); otherwise images already on the server are used. */
  pull?: boolean;
  /** The stack's main service and the stack's own names it answers to there too (see stackMainService). */
  main?: { service: string; aliases: string[] } | null;
};

export async function writeComposeFiles(opts: ComposeRun & { content: string }) {
  await fs.mkdir(opts.dir, { recursive: true });
  // The project directory may be mounted into the stack's containers: never write through a link.
  await replaceFile(path.join(opts.dir, opts.file), opts.content);
  await replaceFile(path.join(opts.dir, ".env"), envFile(opts.vars), 0o600);
}

function composeArgs(opts: Pick<ComposeRun, "projectName" | "dir" | "file">) {
  return ["compose", "-p", opts.projectName, "--project-directory", opts.dir, "-f", path.join(opts.dir, opts.file)];
}

const UP_ARGS = ["up", "-d", "--remove-orphans", "--wait", "--wait-timeout", "300"];

/**
 * `docker compose up` for a stack: containers are created first, joined to the environment
 * network, then started. Every path that (re)creates a stack's containers goes through here.
 */
export async function composeUp(opts: ComposeRun) {
  const pull = opts.pull ? ["--pull", "always"] : [];
  const compose = (args: string[]) =>
    opts.server && !opts.server.local
      ? remoteCompose(opts.server, opts, args, opts.log, opts.signal, opts.redact)
      : run("docker", [...composeArgs(opts), ...args], { isolatedEnv: true, cwd: opts.dir, onLine: opts.log, signal: opts.signal, redact: opts.redact });
  const d = opts.server?.docker ?? docker;
  // Compose replaces changed containers itself, and their logs would go with them.
  await keepingStackLogs(d, opts.projectName, async () => {
    if (opts.envNetwork) {
      await compose(["up", "--no-start", "--build", "--remove-orphans", ...pull]);
      await joinEnvNetwork(d, opts.projectName, opts.envNetwork, opts.main);
      await compose(UP_ARGS);
    } else {
      await compose([...UP_ARGS, "--build", ...pull]);
    }
  });
}

/**
 * Connects a stack's containers to the environment network with only the `<slug>-<service>`
 * alias. Declared in the compose file, the network would also carry each bare service name, and
 * two stacks with a `db` would answer for each other. Docker keeps the connection across
 * restarts; compose recreating a container drops it, hence this after every create.
 */
export async function joinEnvNetwork(d: Docker, projectName: string, network: string, main?: ComposeRun["main"]) {
  const containers = await d.listContainers({ all: true, filters: { label: [`com.docker.compose.project=${projectName}`, `${LABEL.kind}=compose`] } });
  for (const c of containers) {
    const service = c.Labels["com.docker.compose.service"];
    if (!service || c.Labels["com.docker.compose.oneoff"] === "True") continue;
    const info = await d.getContainer(c.Id).inspect();
    const mode = info.HostConfig.NetworkMode ?? "";
    if (mode === "host" || mode === "none" || mode.startsWith("container:") || mode.startsWith("service:")) continue;
    const aliases = [composeAlias(projectName, service), ...(main?.service === service ? main.aliases : [])];
    const current = info.NetworkSettings.Networks?.[network];
    if (current) {
      // Attached by an older version of Serve, through the compose file: with the bare names. Or
      // without the stack's own name, which its main service answers to now (or no longer).
      const has = (current.Aliases ?? []) as string[];
      const own = new Set([...aliases, info.Name.replace(/^\//, ""), c.Id.slice(0, 12)]);
      if (has.every((a) => own.has(a)) && aliases.every((a) => has.includes(a))) continue;
      await d.getNetwork(network).disconnect({ Container: c.Id, Force: true });
    }
    await d.getNetwork(network).connect({ Container: c.Id, EndpointConfig: { Aliases: aliases } });
  }
}

/** Runs `docker compose` on a remote server so relative paths resolve against its copy of the project. */
async function remoteCompose(
  server: ServerCtx,
  opts: Pick<ComposeRun, "projectName" | "dir" | "file">,
  args: string[],
  log?: (line: string) => void,
  signal?: AbortSignal,
  redact: string[] = [],
) {
  const secrets = redact.filter((s) => s && s.length >= 4);
  const clean = (line: string) => secrets.reduce((acc, s) => acc.split(s).join("********"), line);
  const cmd = `cd ${sh(opts.dir)} && docker ${[...composeArgs(opts), ...args].map(sh).join(" ")} 2>&1`;
  const res = await server.exec(cmd, {
    onLine: log ? (line) => void (line.trim() && log(clean(line))) : undefined,
    signal,
    timeoutMs: 30 * 60_000,
  });
  if (res.code !== 0) {
    const output = clean(`${res.stdout}\n${res.stderr}`);
    throw Object.assign(new Error(`docker compose ${args[0]} exited with code ${res.code}`), { output });
  }
  return clean(res.stdout);
}

/** Label on an isolated stack's own network; the proxy joins every network carrying it. */
export const STACK_NETWORK_LABEL = "serve.stack-network";

/** The network compose creates for a stack when the file does not name its default network. */
export const stackNetworkName = (projectName: string) => `${projectName}_default`;

/** `docker compose down` using only the project name (works without files). */
export async function composeDownByProject(projectName: string, removeVolumes: boolean, server?: ServerCtx) {
  const args = ["compose", "-p", projectName, "down", "--remove-orphans"];
  if (removeVolumes) args.push("-v");
  const env = server ? await server.cliEnv().catch(() => null) : {};
  if (env === null) return;
  // The proxy joins isolated stacks' networks; a network with a member cannot be removed.
  const { disconnectProxy } = await import("@/server/docker/networks");
  await disconnectProxy(stackNetworkName(projectName), server).catch(() => {});
  await run("docker", args, { env, isolatedEnv: true }).catch(() => {});
}

/* -------------------------------- Rollbacks ------------------------------- */

/** Why a compose deployment cannot be rolled back, or null when it can. */
export function composeRollbackProblem(dep: { status: string; commitSha: string | null; composeSnapshot: ComposeSnapshot | null }): string | null {
  if (dep.status !== "success") return "Only successful deployments can be restored.";
  const snap = dep.composeSnapshot;
  if (!snap)
    return "This deployment ran before Serve recorded the compose file and images of each deployment, so it cannot be rolled back exactly. Deployments from now on can be.";
  if (!Object.keys(snap.images).length) return "No images were recorded for this deployment, so it cannot be rolled back exactly.";
  if (snap.mode === "git" && (!snap.file || !dep.commitSha)) return "The commit or compose file path of this deployment was not recorded, so it cannot be rolled back.";
  return null;
}

/** Serve's local tag that keeps the image a compose service ran in a deployment. */
export function snapshotTag(slug: string, deploymentId: string, service: string) {
  const tag = `${deploymentId}-${service}`;
  // Docker tags stop at 128 characters; compose service names do not.
  return `serve/compose/${slug}:${tag.length <= 128 ? tag : `${deploymentId}-${createHash("sha256").update(service).digest("hex").slice(0, 16)}`}`;
}

/** The repository of an image reference, as Docker lists it in RepoDigests (docker.io/library/ left out). */
function familiarRepo(ref: string) {
  const name = ref.split("@")[0];
  const slash = name.lastIndexOf("/");
  const colon = name.lastIndexOf(":");
  const repo = colon > slash ? name.slice(0, colon) : name;
  return repo.replace(/^(?:docker\.io|index\.docker\.io)\//, "").replace(/^library\//, "");
}

/** A pullable repo@sha256:… for an image, preferring the repository the compose file named. */
export function pulledDigest(ref: string, repoDigests: string[]): string | null {
  const wanted = familiarRepo(ref);
  return repoDigests.find((d) => familiarRepo(d) === wanted) ?? repoDigests[0] ?? null;
}

export type ImagePin = { image: string; pullPolicy: "never" | "missing" };

/**
 * The image a compose service runs again in a rollback: Serve's tag while it still holds the very
 * image the deployment ran, otherwise the image pulled by its recorded digest. A built image
 * without its tag is gone: building it again would not give the same image.
 */
export function rollbackPin(service: string, entry: ComposeSnapshotImage, localId: string | null, where: string): ImagePin {
  if (localId === entry.id) return { image: entry.tag, pullPolicy: "never" };
  if (entry.digest) return { image: entry.digest, pullPolicy: "missing" };
  throw new Error(
    `The image service ${service} ran in that deployment (${entry.ref}) is no longer on ${where}: Serve keeps the images of the last deployments only (set in the server's settings). It cannot be rolled back exactly.`,
  );
}

/** The compose file with each pinned service on its image: nothing is built, and nothing newer is pulled. */
export function pinComposeImages(content: string, pins: Record<string, ImagePin>): string {
  const doc = parseCompose(content);
  for (const [name, pin] of Object.entries(pins)) {
    const svc = doc.services?.[name];
    if (!svc) throw new Error(`Service ${name} is missing from the recorded compose file.`);
    svc.image = pin.image;
    delete svc.build;
    svc.pull_policy = pin.pullPolicy;
  }
  // Read back by transformCompose with the same YAML version, so every value stays as it was.
  return YAML.stringify(doc);
}

/** The services a compose file builds: their images exist only where they were built. */
export function builtServices(content: string): Set<string> {
  return new Set(
    Object.entries(parseCompose(content).services ?? {})
      .filter(([, svc]) => svc.build !== undefined && svc.build !== null)
      .map(([name]) => name),
  );
}

/**
 * The image each compose service's containers run after a deploy, each kept under Serve's own tag
 * so a rollback finds it. `content`: the file as written. `before`: a rollback's recorded images
 * (its pinned file names Serve's tags instead).
 */
export async function recordComposeImages(
  d: Docker,
  projectName: string,
  serviceId: string,
  deploymentId: string,
  content: string,
  before: Record<string, ComposeSnapshotImage> = {},
): Promise<Record<string, ComposeSnapshotImage>> {
  const built = builtServices(content);
  const containers = await d.listContainers({ all: true, filters: { label: [`com.docker.compose.project=${projectName}`, `${LABEL.service}=${serviceId}`] } });
  const images: Record<string, ComposeSnapshotImage> = {};
  for (const c of containers) {
    const name = c.Labels["com.docker.compose.service"];
    if (!name || images[name] || c.Labels["com.docker.compose.oneoff"] === "True") continue;
    const info = await d.getImage(c.ImageID).inspect();
    const ref = before[name]?.ref ?? c.Image;
    const tag = snapshotTag(projectName, deploymentId, name);
    const colon = tag.lastIndexOf(":");
    await d.getImage(info.Id).tag({ repo: tag.slice(0, colon), tag: tag.slice(colon + 1) });
    // A built image has no registry to come back from (with containerd, Docker still lists a
    // name@digest for it, which no registry serves).
    const digest = before[name] ? before[name].digest : built.has(name) ? null : pulledDigest(ref, info.RepoDigests ?? []);
    images[name] = { ref, id: info.Id, digest, tag };
  }
  return images;
}
