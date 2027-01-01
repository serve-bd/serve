import { DeploymentsList } from "@/screens/service/deployments-list";
import { PageBody } from "@/components/shell/page-header";
import { useService } from "@/frames/service";
import { useTitle } from "@/lib/page/title";

export default function Page() {
  useTitle("Deployments");
  const { frame } = useService();
  return (
    <PageBody>
      <DeploymentsList serviceId={frame.service.id} projectId={frame.project.id} type={frame.service.type} />
    </PageBody>
  );
}
