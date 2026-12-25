import { and, eq, or } from "drizzle-orm";
import { networkAliases } from "@/lib/hostname";
import { db, schema } from "@/server/db";
import { LABEL } from "@/server/docker/client";
import { envNetworkName } from "@/server/docker/networks";
import { namesHost } from "@/server/mesh/plan";
import type { ServerCtx } from "@/server/servers/context";

type Service = Pick<typeof schema.service.$inferSelect, "id" | "slug" | "hostname" | "environmentId">;
/** A running container on the database's network: what it is called, and its variables. */
type Neighbour = { name: string; env: string[] };

/** The names a container answered to that its service no longer has, with the running containers that may still use them. */
export function namesStillUsed(had: string[], now: string[], neighbours: Neighbour[]) {
  return [...new Set(had)]
    .filter((n) => !now.includes(n))
    .map((name) => ({
      name,
      users: neighbours.filter((c) => c.env.some((e) => namesHost(e.slice(e.indexOf("=") + 1), [name]))).map((c) => c.name),
    }))
    .filter((n) => n.users.length);
}

/**
 * Running apps keep the variables they were deployed with, so after a change of the private
 * hostname they still call the database by its old name. A new container would drop that name and
 * cut them off until they are redeployed: it keeps the ones still in use. Read before the old
 * container leaves its network, which forgets its names.
 * ponytail: the database itself only; its pooler and read replicas still change names at once.
 */
export async function oldNames(service: Service, server: ServerCtx) {
  const d = server.docker;
  const network = envNetworkName(service.environmentId);
  const info = await d
    .getContainer(service.slug)
    .inspect()
    .catch(() => null);
  if (!info || info.Config.Labels?.[LABEL.service] !== service.id) return [];
  // Older Docker versions list the container's short id as a name too.
  const had = ((info.NetworkSettings.Networks?.[network]?.Aliases ?? []) as string[]).filter((a) => a !== info.Id.slice(0, 12) && a !== info.Config.Hostname);
  const now = networkAliases(service);
  if (had.every((n) => now.includes(n))) return [];
  const running = await d.listContainers({ filters: { network: [network] } });
  const neighbours = await Promise.all(
    running
      .filter((c) => c.Labels?.[LABEL.service] !== service.id)
      .map(async (c): Promise<Neighbour> => {
        const i = await d
          .getContainer(c.Id)
          .inspect()
          .catch(() => null);
        return { name: c.Labels?.[LABEL.slug] ?? c.Names[0]?.replace(/^\//, "") ?? c.Id.slice(0, 12), env: i?.Config.Env ?? [] };
      }),
  );
  const out: ReturnType<typeof namesStillUsed> = [];
  for (const n of namesStillUsed(had, now, neighbours)) {
    // Given to another service since: it must not answer for two.
    const [taken] = await db
      .select({ id: schema.service.id })
      .from(schema.service)
      .where(or(eq(schema.service.slug, n.name), and(eq(schema.service.environmentId, service.environmentId), eq(schema.service.hostname, n.name))))
      .limit(1);
    if (!taken) out.push({ name: n.name, users: [...new Set(n.users)] });
  }
  return out;
}
