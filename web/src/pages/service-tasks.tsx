import { TasksView } from "@/app/(app)/projects/[projectId]/services/[serviceId]/tasks/tasks-view";
import { PageBody } from "@/components/shell/page-header";
import { tasksProps, useService } from "../service-frame";
import { useTitle } from "../title";

export default function Page() {
  useTitle("Scheduled tasks");
  const { frame } = useService();
  return (
    <PageBody>
      <TasksView {...tasksProps(frame)} />
    </PageBody>
  );
}
