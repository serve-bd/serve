import { DeploymentsList } from "@/app/(app)/projects/[projectId]/services/[serviceId]/deployments-list";
import { PageBody } from "@/components/shell/page-header";
import { useService } from "../service-frame";
import { useTitle } from "../title";

export default function Page() {
  useTitle("Deployments");
  const { frame } = useService();
  return (
    <PageBody>
      <DeploymentsList serviceId={frame.service.id} projectId={frame.project.id} type={frame.service.type} />
    </PageBody>
  );
}
