import { Console } from "@/app/(app)/projects/[projectId]/services/[serviceId]/console/console";
import { NoAccess } from "@/components/no-access";
import { PageBody } from "@/components/shell/page-header";
import { consoleProps, useService } from "../service-frame";
import { useSearchParams } from "@/lib/navigation";
import { useTitle } from "../title";

export default function Page() {
  useTitle("Console");
  const { shell, frame } = useService();
  const container = useSearchParams().get("container");
  if (!shell.access.permissions.includes("console.access")) return <NoAccess permission="console.access" />;
  return (
    <PageBody>
      <Console {...consoleProps(frame, container)} />
    </PageBody>
  );
}
