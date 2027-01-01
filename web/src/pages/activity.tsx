import { type ActivityRow, ActivityRows } from "@/screens/activity/activity-rows";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { usePage } from "@/lib/page/use-page";

export default function Activity() {
  const page = usePage<{ items: ActivityRow[] }>("/api/app/activity", "Activity", { keep: true });
  if (!page.data) return page.state;
  return (
    <>
      <PageHeader title="Activity" />
      <PageBody>
        <ActivityRows items={page.data.items} />
      </PageBody>
    </>
  );
}
