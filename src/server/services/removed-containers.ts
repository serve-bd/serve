import { and, desc, eq } from "drizzle-orm";
import { db, schema } from "@/server/db";

const t = schema.removedContainer;

/** Containers of a service whose logs were kept when Serve removed them, newest first. */
export function listRemoved(serviceId: string) {
  return db
    .select({
      id: t.id,
      containerId: t.containerId,
      deploymentId: t.deploymentId,
      name: t.name,
      image: t.image,
      exitCode: t.exitCode,
      oomKilled: t.oomKilled,
      startedAt: t.startedAt,
      removedAt: t.removedAt,
    })
    .from(t)
    .where(eq(t.serviceId, serviceId))
    .orderBy(desc(t.removedAt));
}

export type RemovedContainerRow = Awaited<ReturnType<typeof listRemoved>>[number];

/** The kept lines of one, each with Docker's timestamp in front. Null when it is no longer kept. */
export async function removedLogs(serviceId: string, id: string) {
  const [row] = await db
    .select({ logs: t.logs })
    .from(t)
    .where(and(eq(t.id, id), eq(t.serviceId, serviceId)));
  return row?.logs ?? null;
}
