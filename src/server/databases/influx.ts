import crypto from "node:crypto";
import type { EngineCreds } from "./engines";

const sh = (s: string) => `'${s.replace(/'/g, `'\\''`)}'`;

/** The organization Serve makes in a new InfluxDB. */
export const INFLUX_ORG = "main";

const host = (c: EngineCreds) => (c.tlsRequired ? "https://127.0.0.1:8086" : "http://127.0.0.1:8086");

/**
 * What the influx command reads from its environment. The saved login of the image is left out:
 * it may be an older one, and it would limit a backup to one organization.
 */
export const influxEnv = (c: EngineCreds) =>
  `INFLUX_HOST=${host(c)}${c.tlsRequired ? " INFLUX_SKIP_VERIFY=true" : ""} INFLUX_CONFIGS_PATH=/tmp/.serve-influx INFLUX_TOKEN=${sh(c.token ?? "")}`;

/** How InfluxDB 2.8 and later keep a token on disk; older versions keep it as it is. */
export const hashedToken = (token: string) => `$influxdb2-sha256$${crypto.createHash("sha256").update(token).digest("base64").replaceAll("+", "-").replaceAll("/", "_")}`;

const intro = (c: EngineCreds) => ["set -e", "d=$(mktemp -d)", `trap 'rm -rf "$d"' EXIT`, `export ${influxEnv(c)}`];

/** The whole server (every organization, bucket, user, token, dashboard and task) as a tar of influx backup's files. */
export const influxBackup = (c: EngineCreds) => [...intro(c), `influx backup "$d" >&2`, `tar -C "$d" -cf - .`].join("\n");

/** Sets the login's password over the API: on a command line every process on the server could read it. */
export function influxPassword(c: EngineCreds, next: string) {
  return [
    `export ${influxEnv(c)}`,
    `id=$(influx user list --name ${sh(c.username)} --hide-headers | cut -f1)`,
    `[ -n "$id" ] || { echo ${sh(`There is no user ${c.username}.`)} >&2; exit 1; }`,
    `printf 'header = "Authorization: Token %s"\\nheader = "Content-Type: application/json"\\ndata = "{\\\\"password\\\\":\\\\"%s\\\\"}"\\n' "$INFLUX_TOKEN" ${sh(next)} | curl -fsS${c.tlsRequired ? "k" : ""} -K - "$INFLUX_HOST/api/v2/users/$id/password"`,
  ].join("\n");
}

/**
 * Restores influx backup's files (a tar on stdin).
 *
 * A backup of this same server holds the token Serve signs in with: everything comes back as it was.
 * One of another server would lock Serve and the apps out with its tokens, so only its buckets and
 * their data are restored. InfluxDB does not restore over a bucket of the same name: the buckets of
 * before are set aside, then deleted, or put back when the restore fails.
 */
export function influxRestore(c: EngineCreds) {
  const token = c.token ?? "";
  const org = c.org ?? INFLUX_ORG;
  return [
    ...intro(c),
    `mkdir "$d/files" && tar -xf - -C "$d/files"`,
    `m=$(find "$d/files" -name '*.manifest' | sort | tail -n 1)`,
    `[ -n "$m" ] || { echo "This is not a backup made with influx backup: it has no manifest." >&2; exit 1; }`,
    `b=$(dirname "$m")`,
    "same=",
    `zcat "$b"/*.bolt.gz 2>/dev/null > "$d/bolt" || true`,
    `grep -qaF ${sh(`"token":"${token}"`)} "$d/bolt" && same=1`,
    // A server that does not hash tokens (before 2.8) could not check a hashed one.
    `if grep -qaF ${sh(hashedToken(token))} "$d/bolt" && influx server-config | grep -q '"use-hashed-tokens": *true'; then same=1; fi`,
    `rm -f "$d/bolt"`,
    `if [ -n "$same" ]; then`,
    `  influx restore --full "$b" 2>&1`,
    ...(c.password ? [`  ( ${influxPassword(c, c.password)}\n  ) || echo "The login has the password it had when the backup was made."`] : []),
    `  exit 0`,
    "fi",
    `buckets() { influx bucket list --org ${sh(org)} --hide-headers | awk -F'\\t+' '$1 != "" && $2 !~ /^_/ { print $1 "\\t" $2 }'; }`,
    `t=$(printf '\\t')`,
    `buckets > "$d/old"`,
    "back() {",
    `  buckets | while IFS="$t" read -r id name; do case "$name" in "serve-old-$id") ;; *) influx bucket delete --id "$id" </dev/null >/dev/null ;; esac; done`,
    `  while IFS="$t" read -r id name; do influx bucket update --id "$id" --name "$name" </dev/null >/dev/null; done < "$d/old"`,
    `  echo "The restore failed. The data of before is in place again." >&2`,
    "  exit 1",
    "}",
    `while IFS="$t" read -r id name; do influx bucket update --id "$id" --name "serve-old-$id" </dev/null >/dev/null; done < "$d/old"`,
    // One organization under another name goes into this server's own.
    `from=$(sed -n 's/^ *"organizationName": "\\(.*\\)",*$/\\1/p' "$m" | sort -u)`,
    "set --",
    `if [ "$(printf '%s\\n' "$from" | wc -l)" -eq 1 ] && [ -n "$from" ] && [ "$from" != ${sh(org)} ]; then set -- --org "$from" --new-org ${sh(org)}; fi`,
    `influx restore "$b" "$@" 2>&1 || back`,
    `while IFS="$t" read -r id name; do influx bucket delete --id "$id" </dev/null >/dev/null; done < "$d/old"`,
    `echo "Restored the buckets and their data. Users, tokens, dashboards and tasks stay as they are here: the backup is of another server."`,
  ].join("\n");
}
