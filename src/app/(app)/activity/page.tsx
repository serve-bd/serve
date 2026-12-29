import { requireOrg } from "@/server/auth";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { ActivityList } from "./activity-list";

export const metadata = { title: "Activity" };

export default async function ActivityPage() {
  const ctx = await requireOrg();
  return (
    <>
      <PageHeader title="Activity" />
      <PageBody>
        <ActivityList ctx={ctx} />
      </PageBody>
    </>
  );
}
