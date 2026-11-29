import { eq, inArray } from "drizzle-orm";
import { db, schema } from "@/server/db";
import { enqueue } from "@/server/queue";
import { logActivity } from "@/server/activity";
import { queueDeployment } from "./create";
import { controlGroups } from "@/lib/service-control";

type Service = typeof schema.service.$inferSelect;
export type ServiceCommand = "stop" | "start" | "restart";

/** Queue a stop, start or restart. A start without containers becomes a deployment. */
export async function requestServiceControl(service: Service, command: ServiceCommand, userId: string | null) {
  if (command === "start") {
    const hasContainers = service.currentDeploymentId || service.type === "database";
    if (!hasContainers) {
      const deploymentId = await queueDeployment(service.id, "manual", { userId });
      return { deploymentId };
    }
  }
  await db
    .update(schema.service)
    .set({ status: command === "stop" ? "stopped" : command === "restart" ? "restarting" : "deploying" })
    .where(eq(schema.service.id, service.id));
  await enqueue(`service.${command}`, { serviceId: service.id }, { concurrencyKey: `service:${service.id}` });
  await logActivity({
    userId,
    projectId: service.projectId,
    action: `service.${command}`,
    targetType: "service",
    targetId: service.id,
    message: `${command === "stop" ? "Stopped" : command === "start" ? "Started" : "Restarted"} ${service.name}`,
  });
  return { deploymentId: null };
}

/** Queue a stop or start of every service in an environment. Answers how many it acts on. */
export async function requestEnvironmentControl(environmentId: string, projectId: string, command: "stop" | "start", userId: string | null) {
  const services = await db.select().from(schema.service).where(eq(schema.service.environmentId, environmentId));
  const groups = controlGroups(services, command);
  const ids = groups.flat();
  if (!ids.length) return { count: 0 };
  // Shown at once, as a single stop or start does. A start without containers deploys and sets its own.
  const shown = services.filter((s) => ids.includes(s.id) && (command === "stop" || s.currentDeploymentId || s.type === "database")).map((s) => s.id);
  if (shown.length)
    await db
      .update(schema.service)
      .set({ status: command === "stop" ? "stopped" : "deploying" })
      .where(inArray(schema.service.id, shown));
  await enqueue("environment.control", { environmentId, command, groups, userId }, { concurrencyKey: `environment-control:${environmentId}` });
  const [env] = await db.select({ name: schema.environment.name }).from(schema.environment).where(eq(schema.environment.id, environmentId));
  await logActivity({
    userId,
    projectId,
    action: `environment.${command}`,
    targetType: "environment",
    targetId: environmentId,
    message: `${command === "stop" ? "Stopped" : "Started"} ${ids.length} service${ids.length === 1 ? "" : "s"} in ${env?.name ?? "an environment"}`,
  });
  return { count: ids.length };
}
