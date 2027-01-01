/** A version tag: optional v, up to four numbers, then a suffix (-alpine, -bookworm). */
const VERSION = /^(v?)(\d+(?:\.\d+){0,3})(-[A-Za-z0-9.-]+)?$/;

function compareVersions(a: string, b: string) {
  const x = a.split(".").map(Number);
  const y = b.split(".").map(Number);
  for (let i = 0; i < Math.max(x.length, y.length); i++) if ((x[i] ?? 0) !== (y[i] ?? 0)) return (x[i] ?? 0) - (y[i] ?? 0);
  return 0;
}

/**
 * The highest tag of the same form as `current` above it: as many numbers, the same prefix and
 * suffix (8-alpine → 9-alpine, never 9-rc1-alpine or 9.1-alpine). Null for tags like latest.
 */
export function newerVersionTag(current: string, tags: string[]): string | null {
  const m = VERSION.exec(current);
  if (!m) return null;
  const parts = m[2].split(".").length;
  // A lone number can be a stray build tag (511 beside 5): it counts when that version has releases too,
  // as the current one has.
  const released = (major: string) => tags.some((t) => VERSION.exec(t)?.[2].startsWith(`${major}.`));
  const checkReleases = parts === 1 && released(m[2]);
  let best: string | null = null;
  let bestVersion = m[2];
  for (const tag of tags) {
    const t = VERSION.exec(tag);
    if (!t || t[1] !== m[1] || (t[3] ?? "") !== (m[3] ?? "") || t[2].split(".").length !== parts) continue;
    // An old date or build number (2021.11.28 beside 1.6.3) is not a later version.
    if (Number(t[2].split(".")[0]) >= 1000 && Number(m[2].split(".")[0]) < 1000) continue;
    if (compareVersions(t[2], bestVersion) > 0 && (!checkReleases || released(t[2]))) {
      best = tag;
      bestVersion = t[2];
    }
  }
  return best;
}

/** Images whose second number is a big step too: their data changes form, or steps cannot be skipped. */
const SECOND_NUMBER_IS_BIG =
  /(^|\/)(mysql|mariadb|mongo|mongodb-community-server|percona|percona-server|meilisearch|qdrant|cockroach|rabbitmq|gitlab-ce|gitlab-ee|goauthentik\/server)$/;

/**
 * Whether going from one version tag to another stays on the same line: the same first number, and
 * for 0.x versions and the images above the same second number too. Anything else can need work.
 */
function sameLine(image: string, from: string, to: string): boolean {
  const a = VERSION.exec(from)?.[2].split(".");
  const b = VERSION.exec(to)?.[2].split(".");
  if (!a || !b || a[0] !== b[0]) return false;
  return !(a[0] === "0" || SECOND_NUMBER_IS_BIG.test(image)) || (a[1] ?? "") === (b[1] ?? "");
}

/** The highest tag above `current` on the same line, or null. */
function smallUpdateTag(image: string, current: string, tags: string[]): string | null {
  return newerVersionTag(
    current,
    tags.filter((t) => sameLine(image, current, t)),
  );
}

const withoutSuffix = (tag: string) => {
  const m = VERSION.exec(tag);
  return m ? m[1] + m[2] : tag;
};

/**
 * The small update that is safe to install without a question: never a version above the one the
 * project itself calls latest, which is often a test release. `newest`: the image is on what
 * latest is, or gets there with this update, so anything higher is not released yet.
 */
export async function safeUpdateTag(
  image: string,
  current: string,
  tags: string[],
  digestOf: (tag: string) => Promise<string | null>,
): Promise<{ tag: string | null; newest: boolean }> {
  const latest = tags.includes("latest") ? await digestOf("latest") : null;
  const highest = smallUpdateTag(image, current, tags);
  if (!latest) return { tag: highest, newest: false };
  let left = tags;
  // A few steps down are enough: test releases are rarely more than some versions ahead.
  for (let i = 0, tag = highest; tag && i < 8; i++) {
    if ((await digestOf(withoutSuffix(tag))) === latest) return { tag, newest: true };
    left = left.filter((t) => t !== tag);
    tag = smallUpdateTag(image, current, left);
  }
  if ((await digestOf(withoutSuffix(current))) === latest) return { tag: null, newest: true };
  // latest went on to another line: the end of this one is released. Otherwise nobody can tell.
  const above = newerVersionTag(current, tags);
  return { tag: above && above !== highest ? highest : null, newest: false };
}

/** Tags without a number (latest, stable, apache) follow every new version, big steps too. */
export const isMovingTag = (tag: string) => !/\d/.test(tag);

/**
 * The version tag that is the very same build as a moving tag, so writing it down changes nothing
 * today. The shortest one wins (5 before 5.3.1: it still gets fixes), except where the second number is a
 * big step: then it has two numbers.
 */
export function fixedTagFor(image: string, moving: string, digests: Record<string, string | null | undefined>): string | null {
  const digest = digests[moving];
  if (!digest || !isMovingTag(moving)) return null;
  // stable or lts that stays behind latest on purpose keeps following its own line.
  const numbers = (d: string | null | undefined) => (d ? Object.keys(digests).flatMap((t) => (digests[t] === d ? (VERSION.exec(t)?.[2] ?? []) : [])) : []);
  const newest = numbers(digests.latest);
  if (newest.length && !numbers(digest).some((n) => newest.includes(n))) return null;
  const same = Object.keys(digests).filter((t) => {
    const m = VERSION.exec(t);
    if (!m || digests[t] !== digest || (!m[2].includes(".") && (m[2] === "0" || SECOND_NUMBER_IS_BIG.test(image))) || Number(m[2].split(".")[0]) > 9999) return false;
    // A suffix only when the moving tag says it too: stable-alpine gives 1.30-alpine.
    return !m[3] || moving === m[3].slice(1) || moving.endsWith(m[3]);
  });
  const parts = (t: string) => (VERSION.exec(t)?.[2] ?? "").split(".").length;
  return same.sort((a, b) => parts(a) - parts(b) || a.length - b.length || a.localeCompare(b))[0] ?? null;
}

/** Who publishes an image: parts of one app share it (ghcr.io/immich-app). An official image is on its own. */
export const ownerOf = (image: string) => image.split("/").slice(0, -1).join("/") || image;

/** The compose file with one image reference replaced; quotes and comments stay. */
export function replaceImage(compose: string, from: string, to: string) {
  const escaped = from.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  return compose.replace(new RegExp(`^(\\s+image:\\s*["']?)${escaped}(?=["'\\s#]|$)`, "gm"), (_, head: string) => head + to);
}

const tagOf = (ref: string) => (ref.lastIndexOf(":") > ref.lastIndexOf("/") ? ref.slice(ref.lastIndexOf(":") + 1) : "latest");

/**
 * What a newer build of a tag means. 8-alpine stays version 8; latest follows every new version,
 * so there it can be a big step.
 */
export function buildNote(i: { ref: string; from?: string | null; to?: string | null }): string {
  const image = i.ref.slice(0, i.ref.lastIndexOf(":") > i.ref.lastIndexOf("/") ? i.ref.lastIndexOf(":") : undefined);
  if (!isMovingTag(tagOf(i.ref))) return "same version, usually security fixes";
  if (i.from && i.to && i.from === i.to) return `still version ${i.to}, usually security fixes`;
  if (i.from && i.to && sameLine(image, i.from, i.to)) return `version ${i.from} to ${i.to}`;
  if (i.from && i.to) return `version ${i.from} to ${i.to}, a big step: make a backup first`;
  if (i.to) return `version ${i.to}, can be a big step: make a backup first`;
  return "can be a new main version: make a backup first";
}
