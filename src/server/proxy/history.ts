import crypto from "node:crypto";
import { and, desc, eq, notInArray } from "drizzle-orm";
import YAML from "yaml";
import { type DiffLine, lineDiff } from "@/lib/line-diff";
import { db, schema } from "@/server/db";
import { newId } from "@/server/id";
import type { ServerProxyConfig } from "@/server/proxy/config";

/** Changes kept per server. */
const KEEP = 50;

/** A secret's stand-in: never the value, but another one when the value changed. */
const hidden = (value: string) => `(hidden ${crypto.createHash("sha256").update(value).digest("hex").slice(0, 6)})`;

/** The settings as text to compare, without passwords and environment values. */
export function proxyConfigText(config: ServerProxyConfig) {
  const clean = structuredClone(config);
  for (const kind of ["nginx", "caddy", "traefik"] as const) {
    const env = clean[kind]?.container?.env;
    if (env) for (const e of env) e.value = hidden(e.value);
  }
  if (clean.traefik?.dashboard?.passwordHash) clean.traefik.dashboard.passwordHash = hidden(clean.traefik.dashboard.passwordHash);
  // Unset values say nothing, and come and go with each save.
  const drop = (v: unknown): unknown =>
    Array.isArray(v)
      ? v.length
        ? v.map(drop)
        : undefined
      : v && typeof v === "object"
        ? Object.fromEntries(
            Object.entries(v)
              .map(([k, x]) => [k, drop(x)])
              .filter(([, x]) => x !== undefined && x !== null),
          )
        : v;
  const text = YAML.stringify(drop(clean), { lineWidth: 0 });
  return text === "{}\n" ? "" : text.trimEnd();
}

/** Remember the settings from before a change that was applied. A save that changed nothing leaves no entry. */
export async function recordProxyChange(serverId: string, before: ServerProxyConfig, after: ServerProxyConfig, note: string, userId: string | null) {
  if (proxyConfigText(before) === proxyConfigText(after)) return;
  await db.insert(schema.proxyHistory).values({ id: newId(), serverId, userId, note, config: before });
  const kept = await db
    .select({ id: schema.proxyHistory.id })
    .from(schema.proxyHistory)
    .where(eq(schema.proxyHistory.serverId, serverId))
    .orderBy(desc(schema.proxyHistory.createdAt))
    .limit(KEEP);
  await db.delete(schema.proxyHistory).where(
    and(
      eq(schema.proxyHistory.serverId, serverId),
      notInArray(
        schema.proxyHistory.id,
        kept.map((k) => k.id),
      ),
    ),
  );
}

export type ProxyChange = { id: string; note: string; by: string | null; at: string; diff: DiffLine[] };

/** The changes of a server's proxy settings, newest first, each with what it changed. */
export async function proxyChanges(serverId: string): Promise<ProxyChange[]> {
  const [rows, [server]] = await Promise.all([
    db
      .select({ change: schema.proxyHistory, by: schema.user.name })
      .from(schema.proxyHistory)
      .leftJoin(schema.user, eq(schema.proxyHistory.userId, schema.user.id))
      .where(eq(schema.proxyHistory.serverId, serverId))
      .orderBy(desc(schema.proxyHistory.createdAt)),
    db.select({ config: schema.server.proxyConfig }).from(schema.server).where(eq(schema.server.id, serverId)),
  ]);
  // Each entry holds the settings before it: those after it are in the next newer one, or in use now.
  let after = proxyConfigText(server?.config ?? {});
  return rows.map(({ change, by }) => {
    const before = proxyConfigText(change.config);
    const diff = lineDiff(before, after);
    after = before;
    return { id: change.id, note: change.note, by, at: change.createdAt.toISOString(), diff };
  });
}
