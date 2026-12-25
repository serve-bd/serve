import { CronExpressionParser } from "cron-parser";
import type { InstanceBackup } from "@/server/settings";

/**
 * Parts of the data directory an instance backup carries. Service volumes, build
 * workspaces, git clones, logs and database backups are left out: they are large and
 * either rebuilt on the next deploy or backed up on their own.
 */
export const INSTANCE_BACKUP_PATHS = ["certs", "letsencrypt", "proxy", "ssh", "services", "docker-compose.yml"] as const;

/** Excluded inside the included paths (tar --exclude patterns, relative to the data dir). */
// services/*/.env and services/*/*/.env: decrypted variables, written again at every deploy.
export const INSTANCE_BACKUP_EXCLUDES = ["proxy/logs", "services/*/repo", "services/*/builds", ".env", "services/*/.env", "services/*/*/.env"] as const;

export type InstanceManifest = {
  format: 1;
  kind: "serve-instance-backup";
  version: string;
  commit: string | null;
  schemaVersion: string;
  createdAt: string;
  database: { file: "database.dump"; format: "pg_dump custom"; serverVersion: string | null };
  files: string[];
  excluded: string[];
  /** The key that decrypts secrets stored in the database is never part of a backup. */
  encryptionKeyIncluded: false;
};

export function buildManifest(input: {
  version: string;
  commit: string | null;
  schemaVersion: string;
  createdAt: Date;
  files: string[];
  pgServerVersion: string | null;
}): InstanceManifest {
  return {
    format: 1,
    kind: "serve-instance-backup",
    version: input.version,
    commit: input.commit,
    schemaVersion: input.schemaVersion,
    createdAt: input.createdAt.toISOString(),
    database: { file: "database.dump", format: "pg_dump custom", serverVersion: input.pgServerVersion },
    files: [...input.files].sort(),
    excluded: [...INSTANCE_BACKUP_EXCLUDES],
    encryptionKeyIncluded: false,
  };
}

/** File name of a bundle: sortable, no characters that need quoting. */
export function bundleName(createdAt: Date, version: string) {
  const stamp = createdAt.toISOString().replace(/[:.]/g, "-").slice(0, 19);
  return `serve-${stamp}-v${version.replace(/[^0-9a-z.-]/gi, "")}.tar.gz.enc`;
}

/**
 * Backups to delete so `keep` successful ones remain. Failed backups older than the newest
 * success go too; a running backup is never touched.
 */
export function expiredBackups(backups: InstanceBackup[], keep: number): InstanceBackup[] {
  const sorted = [...backups].sort((a, b) => b.createdAt.localeCompare(a.createdAt));
  const successes = sorted.filter((b) => b.status === "success");
  const kept = new Set(successes.slice(0, Math.max(1, keep)).map((b) => b.id));
  const newestSuccess = successes[0]?.createdAt ?? null;
  return sorted.filter((b) => {
    if (b.status === "running") return false;
    if (b.status === "success") return !kept.has(b.id);
    return newestSuccess !== null && b.createdAt < newestSuccess;
  });
}

/** Whether a cron schedule fired in the last minute and that run has not been handled. */
export function scheduleDue(cron: string, now: Date, tz: string, lastRunAt: string | null): string | null {
  try {
    const prev = CronExpressionParser.parse(cron, { currentDate: now, tz }).prev().toDate();
    if (now.getTime() - prev.getTime() >= 60_000) return null;
    const key = prev.toISOString();
    return lastRunAt && lastRunAt >= key ? null : key;
  } catch {
    return null;
  }
}

/** Compare dotted versions ("0.10.1" > "0.9.3"). A leading "v" is ignored; pre-release tags sort below the release. */
export function compareVersions(a: string, b: string): number {
  const parse = (v: string) => {
    const [core, pre] = v.replace(/^v/i, "").split("-", 2);
    return { nums: core.split(".").map((n) => Number.parseInt(n, 10) || 0), pre: pre ?? null };
  };
  const x = parse(a);
  const y = parse(b);
  for (let i = 0; i < Math.max(x.nums.length, y.nums.length); i++) {
    const d = (x.nums[i] ?? 0) - (y.nums[i] ?? 0);
    if (d) return Math.sign(d);
  }
  if (x.pre === y.pre) return 0;
  if (x.pre === null) return 1;
  if (y.pre === null) return -1;
  // Numbers in them count as numbers: beta.10 is newer than beta.2.
  return Math.sign(x.pre.localeCompare(y.pre, "en", { numeric: true }));
}

/** The newest release of Serve itself in GitHub's list, betas included. The CLI's releases (cli-v…) share the list. */
export function newestRelease<T extends { tag_name?: string; draft?: boolean }>(releases: T[]): T | null {
  return releases.filter((r) => !r.draft && /^v?\d/.test(r.tag_name ?? "")).reduce<T | null>((a, b) => (a && compareVersions(a.tag_name!, b.tag_name!) >= 0 ? a : b), null);
}

/**
 * The image reference to run after an update: the same repository, pinned to the new version.
 * A floating tag (`latest`, `edge`) or a digest is replaced too, so every install runs an exact
 * release and a rollback has a tag to return to.
 */
export function nextImage(current: string, version: string): string {
  return `${imageRepository(current)}:${version.replace(/^v/i, "")}`;
}

/** The repository part of an image reference: without its tag or digest. */
export function imageRepository(ref: string): string {
  const noDigest = ref.split("@")[0];
  const at = noDigest.lastIndexOf(":");
  return at > noDigest.lastIndexOf("/") ? noDigest.slice(0, at) : noDigest;
}
