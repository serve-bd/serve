import { eq } from "drizzle-orm";
import { redirect } from "next/navigation";
import { PageBody } from "@/components/shell/page-header";
import { requireOrg } from "@/server/auth";
import { db, schema } from "@/server/db";
import { scanView } from "@/server/images/scan";
import { pageService } from "@/server/services/access";
import { ImageUpdatesCard } from "../image-updates-card";
import { SecurityView } from "./security-view";

export const metadata = { title: "Security" };

export default async function SecurityPage(props: PageProps<"/projects/[projectId]/services/[serviceId]/security">) {
  const { projectId, serviceId } = await props.params;
  const ctx = await requireOrg();
  const { service } = await pageService(serviceId, projectId, ctx.org.id);
  const [server] = await db.select({ on: schema.server.imageScan }).from(schema.server).where(eq(schema.server.id, service.serverId));
  if (!server?.on || service.parentServiceId) redirect(`/projects/${projectId}/services/${serviceId}`);
  return (
    <PageBody>
      {/* The usual way to close the holes: the registry has a newer build of the same image. */}
      <ImageUpdatesCard
        serviceId={service.id}
        base={`/projects/${projectId}/services/${service.id}`}
        check={service.imageCheck ?? null}
        isDatabase={service.type === "database"}
        className="mb-6"
      />
      <SecurityView
        serviceId={service.id}
        running={service.status === "running"}
        initial={await scanView(service.id)}
        source={{ type: service.type, fromImage: service.source?.type === "image", check: service.imageCheck ?? null }}
      />
    </PageBody>
  );
}
