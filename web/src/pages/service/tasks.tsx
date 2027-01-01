import { TasksView } from "@/screens/service/tasks/tasks-view";
import { PageBody } from "@/components/shell/page-header";
import { tasksProps, useService } from "@/frames/service";
import { useTitle } from "@/lib/page/title";

export default function Page() {
  useTitle("Scheduled tasks");
  const { frame } = useService();
  return (
    <PageBody>
      <TasksView {...tasksProps(frame)} />
    </PageBody>
  );
}
