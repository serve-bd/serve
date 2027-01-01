import { CronExpressionParser } from "cron-parser";
import { z } from "zod";
import { MONITOR_INTERVALS } from "@/lib/monitor-intervals";
import { headerName, headerValue, origin, redirectsSchema } from "@/lib/service-proxy-config";
export const SERVE_CONFIG_SCHEMA_URL = "https://serve.bd/schema/serve.json";

const cron = z
  .string()
  .trim()
  .min(1)
  .max(100)
  .refine((s) => {
    try {
      CronExpressionParser.parse(s);
      return true;
    } catch {
      return false;
    }
  }, "Use a cron expression like 0 3 * * * (every day at 03:00)");

const command = z.string().trim().min(1, "Enter a command").max(4000);
// A path inside the repository: relative, never leaving it.
const repoPath = z
  .string()
  .trim()
  .min(1)
  .max(500)
  .refine((p) => !p.startsWith("/") && !p.split(/[\\/]/).includes(".."), "Use a path inside the repository, like docker/Dockerfile");
const absolute = z
  .string()
  .trim()
  .regex(/^\/[^:]*$/, "Use an absolute path, like /data")
  .max(500);

const build = z
  .strictObject({
    builder: z.enum(["auto", "dockerfile", "nixpacks", "railpack", "buildpacks", "static"]),
    dockerfile: repoPath,
    target: z.string().trim().min(1).max(200),
    buildpacksBuilder: z
      .string()
      .trim()
      .max(300)
      .regex(/^[a-z0-9][a-z0-9._/:@-]*$/i, "Use an image name like heroku/builder:24"),
    installCommand: command,
    buildCommand: command,
    startCommand: command,
    publishDir: repoPath,
    args: z.record(z.string().trim().min(1).max(200), z.string().max(4000)).refine((r) => Object.keys(r).length <= 100, "Use at most 100 build arguments"),
    noCache: z.boolean(),
    timeoutMinutes: z.number().int().min(1).max(240),
    submodules: z.boolean(),
    watchPaths: z.array(z.string().trim().min(1).max(300)).max(50),
  })
  .partial();

const deploy = z
  .strictObject({
    startCommand: command,
    entrypoint: z.array(z.string().max(4000)).min(1).max(100),
    workingDir: absolute,
    user: z.string().regex(/^[a-zA-Z0-9_.-]+(:[a-zA-Z0-9_.-]+)?$/, "Use a user like node or 1000:1000"),
    port: z.number().int().min(1).max(65535),
    replicas: z.number().int().min(1),
    strategy: z.enum(["rolling", "recreate"]),
    drainSeconds: z.number().int().min(0).max(600),
    preDeployCommand: command,
    postDeployCommand: command,
    restartPolicy: z.enum(["always", "unless-stopped", "on-failure", "no"]),
    crashLimit: z.number().int().min(1).max(1000).nullable(),
    stopSignal: z.enum(["SIGTERM", "SIGINT", "SIGQUIT", "SIGHUP", "SIGUSR1", "SIGUSR2"]),
    stopTimeout: z.number().int().min(0).max(3600),
    init: z.boolean(),
    restartSchedule: cron,
    /** Database services of the same environment, by name, backed up before the pre-deploy command. */
    backupBefore: z.array(z.string().trim().min(1).max(100)).max(20),
  })
  .partial();

const healthcheck = z
  .strictObject({
    path: z
      .string()
      .trim()
      .max(300)
      .regex(/^\/[A-Za-z0-9._~%/?=&+,:@!*()-]*$/, "Use a path like /health"),
    port: z.number().int().min(1).max(65535),
    timeout: z.number().int().min(10).max(1800),
    interval: z.number().int().min(1).max(300),
    startPeriod: z.number().int().min(0).max(1800),
    status: z.string().regex(/^\s*\d{3}(\s*-\s*\d{3})?(\s*,\s*\d{3}(\s*-\s*\d{3})?)*\s*$/, "Use a status or range like 200-399"),
    successes: z.number().int().min(1).max(20),
  })
  .partial();

const resources = z
  .strictObject({
    /** CPU cores, like 0.5 or 2. */
    cpu: z.number().min(0.05).max(256),
    /** Megabytes. */
    memory: z
      .number()
      .int()
      .min(16)
      .max(1024 * 1024),
    memoryReservation: z
      .number()
      .int()
      .min(16)
      .max(1024 * 1024),
    shm: z.number().int().min(1).max(65536),
    logMaxSizeMb: z.number().int().min(1).max(1024),
    logMaxFiles: z.number().int().min(1).max(50),
  })
  .partial();

const task = z.strictObject({
  name: z.string().trim().min(1).max(100),
  schedule: cron,
  command,
  /** Seconds. */
  timeout: z.number().int().min(10).max(86_400).optional(),
  enabled: z.boolean().optional(),
  /** Stacks: the compose service whose container runs it. */
  service: z.string().trim().min(1).max(100).optional(),
});

const volume = z.strictObject({
  name: z
    .string()
    .trim()
    .regex(/^[a-zA-Z0-9][\w.-]*$/, "Volume names use letters, numbers, dots and dashes")
    .max(200),
  path: absolute,
  readOnly: z.boolean().optional(),
});

const file = z.strictObject({
  path: absolute,
  content: z.string().max(256_000, "Files are limited to 250 KB"),
});

const varName = z
  .string()
  .trim()
  .regex(/^[A-Za-z_][A-Za-z0-9_]*$/, "Use variable names like DATABASE_URL");
// A plain value: a reference reads other services' variables, which only the dashboard may grant.
const plainValue = z
  .string()
  .max(32_000)
  .refine((v) => !v.includes("${{"), "References like ${{postgres.DATABASE_URL}} are set in the dashboard, not in serve.json");
const GENERATED = ["password", "strongPassword", "secret", "hex32", "hex16", "base64key"] as const;

const variables = z
  .strictObject({
    /** Names that must have a value before the app is built. */
    required: z.array(varName).max(200),
    /** Plain values the file sets (not secrets: those stay in the dashboard). */
    values: z.record(varName, z.union([plainValue, z.strictObject({ value: plainValue, build: z.boolean().optional(), runtime: z.boolean().optional() })])),
    /** Secrets Serve makes once, when the variable has no value yet. They never leave Serve. */
    generate: z.record(varName, z.enum(GENERATED)),
  })
  .partial();

const http = z
  .strictObject({
    maxBodySize: z
      .string()
      .trim()
      .regex(/^\d{1,6}[kmg]?$/i, "Use a size like 10m or 1g"),
    connectTimeout: z.number().int().min(1).max(3600),
    readTimeout: z.number().int().min(1).max(86_400),
    websockets: z.boolean(),
    buffering: z.boolean(),
    headers: z.record(headerName, headerValue).refine((h) => Object.keys(h).length <= 30, "Use at most 30 headers"),
    securityHeaders: z.boolean(),
    cors: z.array(origin).max(30),
    wwwRedirect: z.enum(["none", "to-apex", "to-www"]),
    gzip: z.boolean(),
    cacheStatic: z.boolean(),
    redirects: redirectsSchema,
  })
  .partial();

const monitor = z
  .strictObject({
    enabled: z.boolean(),
    /** http requests the app's primary domain; container checks the containers run. */
    kind: z.enum(["http", "container"]),
    path: z
      .string()
      .trim()
      .max(500)
      .regex(/^\/[^\s]*$/, "Start the path with /"),
    expectedStatus: z
      .string()
      .trim()
      .regex(/^\s*([1-5]xx|\d{3}(\s*-\s*\d{3})?)(\s*,\s*([1-5]xx|\d{3}(\s*-\s*\d{3})?))*\s*$/, "Use codes and ranges like 200-399, 200,204 or 2xx"),
    keyword: z.string().trim().min(1).max(200),
    /** Seconds between checks. */
    interval: z.union(MONITOR_INTERVALS.map((n) => z.literal(n)) as unknown as [z.ZodLiteral<number>, z.ZodLiteral<number>]),
    /** Milliseconds. */
    timeout: z.number().int().min(1000).max(30_000),
    /** Failed checks in a row before the app counts as down. */
    failures: z.number().int().min(1).max(10),
  })
  .partial();

/** Everything a serve.json sets for one deploy: the file, or an environment's or previews' block. */
const settingsShape = {
  build: build.optional(),
  deploy: deploy.optional(),
  healthcheck: healthcheck.optional(),
  resources: resources.optional(),
  tasks: z.array(task).max(50).optional(),
  volumes: z.array(volume).max(50).optional(),
  files: z.array(file).max(20).optional(),
  variables: variables.optional(),
  http: http.optional(),
  monitor: monitor.optional(),
};

function settingsChecks(c: z.infer<z.ZodObject<typeof settingsShape>>, ctx: z.RefinementCtx) {
  const names = new Set<string>();
  for (const [i, t] of (c.tasks ?? []).entries()) {
    if (names.has(t.name)) ctx.addIssue({ code: "custom", path: ["tasks", i, "name"], message: `Two tasks are named "${t.name}". Give each task its own name.` });
    names.add(t.name);
  }
  const mounted = new Set<string>();
  const mounts = [...(c.volumes ?? []).map((v, i) => ["volumes", i, v.path] as const), ...(c.files ?? []).map((f, i) => ["files", i, f.path] as const)];
  for (const [list, i, p] of mounts) {
    const norm = p.length > 1 ? p.replace(/\/+$/, "") : p;
    if (norm === "/") ctx.addIssue({ code: "custom", path: [list, i, "path"], message: "Mount a path inside the container, like /data, not / itself." });
    else if (mounted.has(norm)) ctx.addIssue({ code: "custom", path: [list, i, "path"], message: `${norm} is mounted twice.` });
    mounted.add(norm);
  }
  if (c.resources?.memoryReservation && c.resources.memory && c.resources.memoryReservation > c.resources.memory)
    ctx.addIssue({ code: "custom", path: ["resources", "memoryReservation"], message: "The reservation must not be above the memory limit." });
  for (const key of Object.keys(c.variables?.generate ?? {}))
    if (key in (c.variables?.values ?? {})) ctx.addIssue({ code: "custom", path: ["variables", "generate", key], message: `${key} has a value and is generated: keep one.` });
}

export const serveConfigSchema = z
  .strictObject({
    $schema: z.string().max(500).optional(),
    ...settingsShape,
    /** Per environment, by name: merged over the settings above for services in that environment. */
    environments: z
      .record(z.string().trim().min(1).max(64), z.strictObject(settingsShape))
      .refine((e) => Object.keys(e).length <= 20, "Use at most 20 environments")
      .optional(),
    /** Merged last for pull request previews. */
    previews: z.strictObject(settingsShape).optional(),
  })
  .superRefine(settingsChecks);
