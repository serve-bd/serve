import type * as React from "react";
import { RadioTower } from "lucide-react";
import { NewStatusPageButton, StatusPageList } from "@/screens/status-pages/status-page-list";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { Card, EmptyState } from "@/components/ui/misc";
import { usePage } from "@/lib/page/use-page";

/** `add` is there for those who may make one; `list` when there are any. */
type Data = { list: React.ComponentProps<typeof StatusPageList> | null; add: object | null };

export default function Page() {
  const page = usePage<Data>("/api/app/page/status-pages", "Status pages", { keep: true });
  if (!page.data) return page.state;
  const { list, add } = page.data;
  return (
    <>
      <PageHeader title="Status pages" actions={add && list ? <NewStatusPageButton /> : undefined} />
      <PageBody>
        {list ? (
          <StatusPageList {...list} />
        ) : (
          <Card>
            <EmptyState
              icon={<RadioTower />}
              title="No status pages yet"
              description={
                add
                  ? "Create one: it starts with your services that have an uptime check, as a draft only your team can see."
                  : "Members who manage status pages can create one here."
              }
              action={add ? <NewStatusPageButton /> : undefined}
            />
          </Card>
        )}
      </PageBody>
    </>
  );
}
