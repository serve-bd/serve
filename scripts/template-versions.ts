/**
 * Keeps the image versions in templates/ up to date.
 *   pnpm templates:versions          small updates are written, each big one is asked
 *   pnpm templates:versions --list   change nothing, only write the report
 *
 * Apps with a known risk (NOTES) get the version that latest is today; the others follow latest. A stack made from a template keeps its own
 * copy of the compose file, so nobody who already runs one moves to a new main version by this.
 * The report is .data/template-versions.html. Look-ups are kept for 12 hours (--fresh asks again).
 */
import fs from "node:fs";
import path from "node:path";
import readline from "node:readline/promises";
import { fixedTagFor, isMovingTag, newerVersionTag, ownerOf, replaceImage, safeUpdateTag } from "../src/lib/image-versions";
import { splitImage } from "../src/server/registries/image-name";
import { buildCatalog, INDEX_FILE, serializeCatalog, TEMPLATES_DIR } from "./templates";

const DATA = path.resolve(__dirname, "../.data");
const CACHE = path.join(DATA, "template-versions.json");
const REPORT = path.join(DATA, "template-versions.html");
const CACHE_MS = 12 * 60 * 60_000;

/**
 * What a big step needs, for the apps where starting the new image is not enough. Only these get a
 * fixed version instead of latest: add an app here when its own docs say that it cannot just jump.
 */
const NOTES: [RegExp, string][] = [
  [
    /(^|\/)(postgres|pgvector|postgis|timescaledb(-ha)?|vectorchord-postgres|paradedb)$/,
    "PostgreSQL does not open data of another main version. Old data needs a dump and restore. From 18 on, the data folder in the image moved too.",
  ],
  [/(^|\/)(mysql|percona(-server)?)$/, "One LTS at a time (8.0, 8.4, 9.7). There is no way back without a backup."],
  [/(^|\/)mariadb$/, "Upgrades its data at start only with MARIADB_AUTO_UPGRADE=1. There is no way back without a backup."],
  [/(^|\/)(mongo|mongodb-community-server)$/, "One main version at a time, and the compatibility version must be raised in between."],
  [/(^|\/)(elasticsearch|kibana)$/, "Go to the last minor version of the old line first. Elasticsearch and Kibana must have the same version."],
  [/(^|\/)opensearch(-dashboards)?$/, "Go to the last minor version of the old line first."],
  [/(^|\/)meilisearch$/, "Even a second-number step can refuse old data: it needs a dump, or the upgrade option of the new version."],
  [/(^|\/)qdrant$/, "One second-number step at a time."],
  [/(^|\/)rabbitmq$/, "Turn on all feature flags before the step, or the new version does not start."],
  [/(^|\/)cockroach$/, "One yearly release at a time, then finalize."],
  [/(^|\/)(neo4j|influxdb|clickhouse-server|clickhouse)$/, "A database: read its upgrade guide and make a backup first."],
  [/goauthentik\/server$/, "One release at a time (2026.8, 2026.11), not several at once."],
  [/(^|\/)nextcloud$/, "One main version at a time. Skipping one stops the upgrade."],
  [/(^|\/)gitlab-(ce|ee)$/, "Has fixed stops that cannot be skipped. Use GitLab's upgrade path tool."],
  [/(^|\/)sonarqube$/, "Upgrade through each LTA version, then confirm at /setup."],
  [/(^|\/)immich-(server|machine-learning)$/, "Main versions need changes to the stack. Server and machine learning must have the same version."],
  [/(^|\/)tubearchivist(-es)?$/, "The search database must fit the version of the app, and Elasticsearch goes one main version at a time."],
  [/(^|\/)keycloak$/, "Main versions change settings and options: read the upgrading guide."],
  [/(^|\/)directus$/, "Main versions have a list of breaking changes to go through first."],
  [/(^|\/)peertube$/, "Some versions need a migration script, run by hand and in order."],
  [/(^|\/)paperless-ngx$/, "A new main version starts only from the last release of the one before."],
  [/(^|\/)mediawiki$/, "Run maintenance/update.php after each step. Very old versions need a stop in between."],
  [/(^|\/)alpine-moodle$/, "Each main version needs a certain older version first."],
  [/(^|\/)rocket\.chat$/, "One main version at a time, and each one supports only certain MongoDB versions."],
  [/(^|\/)appsmith-(ce|ee)$/, "Has checkpoint versions that cannot be skipped."],
  [/(^|\/)baserow$/, "The PostgreSQL inside the image does not upgrade its data by itself."],
  [/(^|\/)weblate$/, "Upgrades only from this or the previous year's versions."],
  [/(^|\/)jellyfin$/, "Some versions upgrade only from the last release of the one before."],
  [/(^|\/)pocketbase$/, "Before 1.0 the second number can break hooks and migrations."],
  [/(^|\/)(zabbix-\S+)$/, "Server, web and agent parts must have the same version."],
];
const noteFor = (image: string) => NOTES.find(([re]) => re.test(image))?.[1] ?? null;

type Registry = { at: number; tags: string[]; digests: Record<string, string | null>; error?: string };
type Use = { id: string; ref: string; image: string; tag: string };

const VERSIONISH = /^v?\d+(\.\d+){0,3}$/;
const ACCEPT = [
  "application/vnd.oci.image.index.v1+json",
  "application/vnd.docker.distribution.manifest.list.v2+json",
  "application/vnd.oci.image.manifest.v1+json",
  "application/vnd.docker.distribution.manifest.v2+json",
].join(",");
const byVersion = (a: string, b: string) => b.replace(/^v/, "").localeCompare(a.replace(/^v/, ""), "en", { numeric: true });

async function ask(url: string, init: RequestInit = {}): Promise<Response> {
  for (let attempt = 0; ; attempt++) {
    const res = await fetch(url, { ...init, signal: AbortSignal.timeout(15_000) }).catch((e: Error) => e);
    const retry = res instanceof Error || res.status === 429 || res.status >= 500;
    if (!retry) return res;
    // Docker Hub allows 180 look-ups a minute and says when the next minute starts. A registry that
    // does not say is asked once more only.
    const reset = res instanceof Error ? 0 : Number(res.headers.get("x-ratelimit-reset") ?? 0) * 1000 - Date.now();
    const after = res instanceof Error ? 0 : Number(res.headers.get("retry-after") ?? 0) * 1000;
    const told = Math.max(reset, after);
    if (attempt >= (told > 0 ? 4 : 1)) {
      if (res instanceof Error) throw res;
      return res;
    }
    await new Promise((r) => setTimeout(r, told > 0 ? Math.min(told, 65_000) : 3000));
  }
}

/** Docker Hub's website API: tags with their digests, newest first, without using up pulls. */
async function fromHub(repo: string, wanted: string[]): Promise<Omit<Registry, "at">> {
  const out: Omit<Registry, "at"> = { tags: [], digests: {} };
  const base = `https://hub.docker.com/v2/repositories/${repo}/tags`;
  type Tag = { name: string; digest?: string };
  for (let page = 1; page <= 5; page++) {
    const res = await ask(`${base}?page_size=100&page=${page}`);
    if (!res.ok) {
      if (page === 1) out.error = `HTTP ${res.status}`;
      break;
    }
    const body = (await res.json()) as { results: Tag[]; next: string | null };
    for (const t of body.results) {
      out.tags.push(t.name);
      out.digests[t.name] = t.digest ?? null;
    }
    if (!body.next || (page >= 2 && out.tags.filter((t) => VERSIONISH.test(t)).length >= 5)) break;
  }
  for (const tag of wanted) {
    if (out.digests[tag]) continue;
    const res = await ask(`${base}/${tag}`);
    out.digests[tag] = res.ok ? (((await res.json()) as Tag).digest ?? null) : null;
    if (res.ok && !out.tags.includes(tag)) out.tags.push(tag);
  }
  return out;
}

async function fromRegistry(host: string, repo: string, wanted: string[]): Promise<Omit<Registry, "at">> {
  const out: Omit<Registry, "at"> = { tags: [], digests: {} };
  const base = `https://${host}/v2/${repo}`;
  let headers: Record<string, string> = {};
  let url: string | null = `${base}/tags/list?n=1000`;
  const first = await ask(url);
  if (first.status === 401) {
    const how = first.headers.get("www-authenticate") ?? "";
    const part = (k: string) => new RegExp(`${k}="([^"]*)"`).exec(how)?.[1];
    const realm = new URL(part("realm") ?? "");
    if (part("service")) realm.searchParams.set("service", part("service") as string);
    realm.searchParams.set("scope", `repository:${repo}:pull`);
    const token = (await (await ask(realm.href)).json()) as { token?: string; access_token?: string };
    headers = { authorization: `Bearer ${token.token ?? token.access_token}` };
  }
  for (let page = 0; url && page < 80; page++) {
    const res: Response = await ask(url, { headers });
    if (!res.ok) {
      out.error = `HTTP ${res.status}`;
      break;
    }
    out.tags.push(...(((await res.json()) as { tags: string[] | null }).tags ?? []));
    const next = /<([^>]+)>/.exec(res.headers.get("link") ?? "")?.[1];
    url = next ? new URL(next, base).href : null;
  }
  const digestOf = async (tag: string) => {
    const res = await ask(`${base}/manifests/${tag}`, { method: "HEAD", headers: { ...headers, accept: ACCEPT } });
    out.digests[tag] = res.ok ? res.headers.get("docker-content-digest") : null;
  };
  const newest = out.tags.filter((t) => VERSIONISH.test(t) && Number.parseInt(t.replace(/^v/, ""), 10) <= 9999).sort(byVersion);
  await Promise.all([...new Set([...wanted, ...newest.slice(0, 8)])].map(digestOf));
  // The shorter forms of a version that matches: 5.3 and 5 for 5.3.1.
  const short = new Set<string>();
  for (const w of wanted.filter(isMovingTag)) {
    for (const t of newest.slice(0, 6).filter((x) => out.digests[x] && out.digests[x] === out.digests[w])) {
      const parts = t.split(".");
      for (let n = 1; n < parts.length; n++) if (out.tags.includes(parts.slice(0, n).join("."))) short.add(parts.slice(0, n).join("."));
    }
  }
  await Promise.all([...short].filter((t) => !(t in out.digests)).map(digestOf));
  return out;
}

/** Registries too slow or too long to list, and an image with the same versions. */
const SAME_VERSIONS: Record<string, string> = {
  "docker.elastic.co/elasticsearch/elasticsearch": "elasticsearch",
  "docker.elastic.co/kibana/kibana": "kibana",
  "ghcr.io/immich-app/immich-machine-learning": "ghcr.io/immich-app/immich-server",
  "docker.n8n.io/n8nio/n8n": "n8nio/n8n",
  "registry.rocket.chat/rocketchat/rocket.chat": "rocketchat/rocket.chat",
};

async function lookUp(uses: Use[], fresh: boolean): Promise<Record<string, Registry>> {
  const cache: Record<string, Registry> = !fresh && fs.existsSync(CACHE) ? JSON.parse(fs.readFileSync(CACHE, "utf8")) : {};
  const wanted = new Map<string, Set<string>>();
  for (const u of uses) wanted.set(u.image, (wanted.get(u.image) ?? new Set(["latest"])).add(u.tag));
  const todo = [...wanted.keys()].filter((i) => {
    const c = cache[i];
    return !c || c.error || Date.now() - c.at > CACHE_MS || [...(wanted.get(i) ?? [])].some((t) => !(t in c.digests));
  });
  const total = todo.length;
  let done = 0;
  const save = () => {
    fs.mkdirSync(DATA, { recursive: true });
    fs.writeFileSync(CACHE, JSON.stringify(cache));
  };
  const worker = async () => {
    for (let image = todo.pop(); image; image = todo.pop()) {
      const { host, repo } = splitImage(SAME_VERSIONS[image] ?? image);
      const tags = [...(wanted.get(image) ?? [])];
      try {
        cache[image] = { at: Date.now(), ...(host === "docker.io" ? await fromHub(repo, tags) : await fromRegistry(host, repo, tags)) };
      } catch (e) {
        cache[image] = { at: Date.now(), tags: [], digests: {}, error: (e as Error).message };
      }
      save();
      if (++done % 25 === 0) console.log(`Looked up ${done} of ${total} images`);
    }
  };
  await Promise.all(Array.from({ length: 8 }, worker));
  save();
  return cache;
}

function readUses(): Use[] {
  return buildCatalog().catalog.templates.flatMap((t) =>
    [...t.compose.matchAll(/^\s+image:\s*["']?([^"'\s#]+)/gm)]
      .map((m) => m[1])
      .filter((ref) => !ref.includes("@") && !ref.includes("$"))
      .map((ref) => {
        const { tag } = splitImage(ref);
        return { id: t.id, ref, image: tag ? ref.slice(0, -tag.length - 1) : ref, tag: tag ?? "latest" };
      }),
  );
}

/** Parts of one app come from one owner with one tag, and must keep having one version. */
export function partsOfApp(uses: Use[]): Map<Use, Use[]> {
  const groups = new Map<string, Use[]>();
  for (const u of uses) {
    const key = `${u.id} ${ownerOf(u.image)} ${u.tag}`;
    groups.set(key, [...(groups.get(key) ?? []), u]);
  }
  return new Map(uses.map((u) => [u, groups.get(`${u.id} ${ownerOf(u.image)} ${u.tag}`) as Use[]]));
}

type Row = { use: Use; fixed: string | null; small: string | null; big: string | null; why: string | null };

export async function plan(uses: Use[], registry: Record<string, Registry>): Promise<Row[]> {
  const groups = partsOfApp(uses);
  const planned = uses.map(async (use) => {
    const parts = [...new Set((groups.get(use) as Use[]).map((u) => u.image))].map((i) => registry[i]);
    const reg = registry[use.image];
    const row: Row = { use, fixed: null, small: null, big: null, why: reg?.error ? `The registry did not answer: ${reg.error}` : null };
    if (!reg || reg.error) return row;
    if (isMovingTag(use.tag)) {
      // Every other app may follow latest: it takes a new version by itself.
      if (!noteFor(use.image)) return { ...row, why: null };
      const all = parts.map((p) => fixedTagFor(use.image, use.tag, p?.digests ?? {}));
      if (all.every(Boolean)) row.fixed = fixedTagFor(use.image, use.tag, reg.digests);
      else if (fixedTagFor(use.image, use.tag, reg.digests)) row.why = "Another part of this app has no matching version";
      else
        row.why = reg.tags.some((t) => VERSIONISH.test(t))
          ? "No version is the same build as this tag, or the tag stays behind latest on purpose"
          : "No plain version numbers found";
      return row;
    }
    // Only versions every part has.
    const tags = reg.tags.filter((t) => parts.every((p) => p?.tags.includes(t)));
    const safe = await safeUpdateTag(use.image, use.tag, tags, async (t) => reg.digests[t] ?? null);
    row.small = safe.tag;
    const highest = safe.newest ? null : newerVersionTag(use.tag, tags);
    row.big = highest && highest !== row.small ? highest : null;
    if (!row.small && !row.big && !reg.digests[use.tag]) row.why = "This tag does not exist any more";
    return row;
  });
  const rows = await Promise.all(planned);
  // Parts that cannot make the same small step do not make it alone: it is asked for all of them.
  const small = new Map(rows.map((r) => [r.use, r.small]));
  for (const r of rows) {
    const parts = groups.get(r.use) as Use[];
    if (parts.every((p) => small.get(p) === small.get(r.use))) continue;
    r.big ??= newerVersionTag(
      r.use.tag,
      registry[r.use.image].tags.filter((t) => parts.every((p) => registry[p.image]?.tags.includes(t))),
    );
    r.small = null;
  }
  return rows;
}

function write(use: Use, to: string) {
  const file = path.join(TEMPLATES_DIR, use.id, "compose.yml");
  fs.writeFileSync(file, replaceImage(fs.readFileSync(file, "utf8"), use.ref, `${use.image}:${to}`));
}

const esc = (s: string) => s.replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c] as string);

type Line = { image: string; from: string; to: string; ids: string[]; text: string };
/** One line for each step, with the templates it is for. */
function lines(rows: Row[], to: (r: Row) => string | null, text: (r: Row) => string): Line[] {
  const map = new Map<string, Line>();
  for (const r of rows) {
    const target = to(r);
    if (target === null) continue;
    const key = `${r.use.image} ${r.use.tag} ${target}`;
    const line = map.get(key) ?? { image: r.use.image, from: r.use.tag, to: target, ids: [], text: text(r) };
    if (!line.ids.includes(r.use.id)) line.ids.push(r.use.id);
    map.set(key, line);
  }
  return [...map.values()].sort((a, b) => b.ids.length - a.ids.length || a.image.localeCompare(b.image));
}

function report(rows: Row[], applied: boolean, accepted: Set<string>) {
  const big = lines(
    rows,
    (r) => r.big,
    (r) => noteFor(r.use.image) ?? "",
  );
  const sections: [string, string, Line[]][] = [
    [
      "Big steps",
      "A new main version, or one the project does not call latest yet. The script asks before it writes one.",
      big.map((l) => ({ ...l, text: `${accepted.has(`${l.image} ${l.from} ${l.to}`) ? "Accepted. " : ""}${l.text}` })),
    ],
    [
      "Small updates",
      applied ? "Written to the templates." : "Not written yet.",
      lines(
        rows,
        (r) => r.small,
        () => "",
      ),
    ],
    [
      "Now a fixed version",
      applied ? "These cannot just jump to a new main version. The new tag is the same build today." : "Not written yet. The new tag is the same build today.",
      lines(
        rows,
        (r) => r.fixed,
        (r) => noteFor(r.use.image) ?? "",
      ),
    ],
    [
      "Still without a fixed version",
      "Known risk or no answer: look at these by hand.",
      lines(
        rows,
        (r) => (r.why ? "" : null),
        (r) => r.why ?? "",
      ),
    ],
  ];
  const current = rows.filter((r) => !r.big && !r.small && !r.fixed && !r.why);
  const ids = new Set(rows.map((r) => r.use.id));
  const table = (l: Line[]) =>
    `<div class="wrap"><table><thead><tr><th>Image<th>Now<th>New<th>Templates<th>Note</thead><tbody>${l
      .map(
        (x) =>
          `<tr><td>${esc(x.image)}<td>${esc(x.from)}<td>${esc(x.to)}<td>${x.ids.length > 3 ? `<details><summary>${x.ids.length} templates</summary>${esc(x.ids.join(", "))}</details>` : esc(x.ids.join(", "))}<td>${esc(x.text)}`,
      )
      .join("")}</tbody></table></div>`;
  const html = `<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>Template versions</title><style>
:root{color-scheme:light dark;--line:light-dark(#e4e4e7,#2a2a2e);--dim:light-dark(#63636b,#a1a1aa)}
body{font:14px/1.5 system-ui,sans-serif;max-width:1100px;margin:0 auto;padding:32px 16px;background:light-dark(#fff,#111113);color:light-dark(#18181b,#ededf0)}
h1{font-size:22px;margin:0}h2{font-size:16px;margin:36px 0 2px}p{margin:0 0 12px;color:var(--dim)}input{font:inherit;width:100%;box-sizing:border-box;padding:8px 12px;margin-top:16px;border:1px solid var(--line);border-radius:8px;background:transparent}
.wrap{overflow-x:auto;border:1px solid var(--line);border-radius:10px}table{border-collapse:collapse;width:100%}th,td{text-align:left;padding:8px 12px;border-top:1px solid var(--line);vertical-align:top}thead th{border-top:0;font-weight:500;color:var(--dim)}
td:nth-child(-n+3){font:12.5px/1.7 ui-monospace,monospace;overflow-wrap:anywhere}td:nth-child(2),td:nth-child(3){min-width:90px}td:last-child{color:var(--dim);max-width:340px}summary{cursor:pointer}</style>
<h1>Template versions</h1><p>${new Date().toISOString().slice(0, 10)}. ${ids.size} templates, ${rows.length} images. ${current.length} images need nothing.</p>
<input type="search" placeholder="Search an image or template" aria-label="Search" oninput="for(const r of document.querySelectorAll('tbody tr'))r.hidden=!r.textContent.toLowerCase().includes(this.value.toLowerCase())">
${sections.map(([title, text, l]) => `<h2>${title} (${l.length})</h2><p>${text}</p>${l.length ? table(l) : ""}`).join("")}
<h2>Up to date (${current.length})</h2><p>The newest version of its kind already, or an app that may follow latest.</p>${table(
    lines(
      current,
      () => "",
      () => "",
    ),
  )}</html>`;
  fs.writeFileSync(REPORT, html);
}

async function main() {
  const list = process.argv.includes("--list");
  const uses = readUses();
  const registry = await lookUp(uses, process.argv.includes("--fresh"));
  const rows = await plan(uses, registry);
  const accepted = new Set<string>();
  if (!list) {
    for (const r of rows) if (r.fixed ?? r.small) write(r.use, (r.fixed ?? r.small) as string);
    // One question for all parts of an app.
    const groups = partsOfApp(uses);
    const first = (u: Use) => (groups.get(u) as Use[])[0];
    const big = lines(
      rows.filter((r) => first(r.use).image === r.use.image),
      (r) => r.big,
      () => "",
    );
    if (big.length && process.stdin.isTTY) {
      const rl = readline.createInterface({ input: process.stdin, output: process.stdout });
      console.log(`\n${big.length} big steps. Enter keeps the version; q stops asking.\n`);
      for (const l of big) {
        const note = noteFor(l.image);
        const names = l.ids.length > 6 ? `${l.ids.slice(0, 6).join(", ")} and ${l.ids.length - 6} more` : l.ids.join(", ");
        const answer = (await rl.question(`${l.image}  ${l.from} -> ${l.to}\n  ${names}\n${note ? `  ${note}\n` : ""}  Change it? [y/N/q] `)).trim().toLowerCase();
        if (answer === "q") break;
        if (answer === "y" || answer === "yes") accepted.add(`${l.image} ${l.from} ${l.to}`);
      }
      rl.close();
      for (const r of rows) {
        if (!r.big || !accepted.has(`${first(r.use).image} ${r.use.tag} ${r.big}`)) continue;
        // The small update of this image may be in the file already.
        write(r.small ? { ...r.use, ref: `${r.use.image}:${r.small}` } : r.use, r.big);
      }
    }
    const { catalog, problems } = buildCatalog();
    if (problems.length) throw new Error(problems.join("\n"));
    fs.writeFileSync(INDEX_FILE, serializeCatalog(catalog));
  }
  report(rows, !list, accepted);
  const count = (f: (r: Row) => unknown) => rows.filter(f).length;
  console.log(
    `\n${list ? "Nothing changed. Found" : "Done"}: ${count((r) => r.fixed)} images to a fixed version, ${count((r) => r.small)} small updates, ${count((r) => r.big)} images with a big step (${accepted.size} accepted), ${count((r) => r.why)} left alone.`,
  );
  console.log(`Report: ${REPORT}`);
}

if (require.main === module) {
  main().catch((e) => {
    console.error((e as Error).message);
    process.exit(1);
  });
}
