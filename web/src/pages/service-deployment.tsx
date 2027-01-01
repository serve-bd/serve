import type * as React from "react";
import { useParams } from "react-router";
import { DeploymentView } from "@/app/(app)/projects/[projectId]/services/[serviceId]/deployments/[deploymentId]/deployment-view";
import { PageBody } from "@/components/shell/page-header";
import { useServiceApi } from "../service-frame";
import { usePage } from "../use-page";

export default function Page() {
  const { deploymentId = "" } = useParams();
  const page = usePage<React.ComponentProps<typeof DeploymentView>>(useServiceApi(`deployments/${encodeURIComponent(deploymentId)}`), "Deployment");
  if (!page.data) return page.state;
  return (
    <PageBody>
      <DeploymentView key={deploymentId} {...page.data} />
    </PageBody>
  );
}
