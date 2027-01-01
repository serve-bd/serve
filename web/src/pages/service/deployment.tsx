import type * as React from "react";
import { useParams } from "react-router";
import { DeploymentView } from "@/screens/service/deployments/deployment-view";
import { PageBody } from "@/components/shell/page-header";
import { useServiceApi } from "@/frames/service";
import { usePage } from "@/lib/page/use-page";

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
