import type * as React from "react";
import { ImageUpdatesCard } from "@/app/(app)/projects/[projectId]/services/[serviceId]/image-updates-card";
import { SecurityView } from "@/app/(app)/projects/[projectId]/services/[serviceId]/security/security-view";
import { PageBody } from "@/components/shell/page-header";
import { useService, useServiceApi } from "../service-frame";
import { usePage } from "../use-page";

export default function Page() {
  const { frame } = useService();
  type Props = React.ComponentProps<typeof SecurityView>;
  const page = usePage<Omit<Props, "source"> & { source: Props["source"] & { check: React.ComponentProps<typeof ImageUpdatesCard>["check"] } }>(
    useServiceApi("security"),
    "Security",
  );
  if (!page.data) return page.state;
  const { source } = page.data;
  return (
    <PageBody>
      {/* The usual way to close the holes: the registry has a newer build of the same image. */}
      <ImageUpdatesCard
        serviceId={frame.service.id}
        base={`/projects/${frame.project.id}/services/${frame.service.id}`}
        check={source.check}
        isDatabase={source.type === "database"}
        className="mb-6"
      />
      <SecurityView {...page.data} />
    </PageBody>
  );
}
