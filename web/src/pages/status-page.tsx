import type * as React from "react";
import { useParams } from "react-router";
import { StatusPageEditor } from "@/app/(app)/status-pages/[pageId]/editor";
import { visibilityBadge } from "@/app/(app)/status-pages/badges";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { Badge } from "@/components/ui/misc";
import { useSearchParams } from "@/lib/navigation";
import { useTitle } from "../title";
import { usePage } from "../use-page";

type Props = React.ComponentProps<typeof StatusPageEditor>;

export default function Page() {
  const { pageId = "" } = useParams();
  const tab = useSearchParams().get("tab");
  const page = usePage<{ view: Omit<Props, "tab"> }>(`/api/app/page/status-page/${encodeURIComponent(pageId)}`, "Status page");
  const shown = page.data?.view.data.page;
  useTitle(shown?.name ?? "");
  if (!page.data || !shown) return page.state;
  const badge = visibilityBadge[shown.visibility];
  return (
    <>
      <PageHeader
        title={
          <span className="flex items-center gap-2.5">
            {shown.name} <Badge tone={badge.tone}>{badge.label}</Badge>
          </span>
        }
        breadcrumbs={[{ label: "Status pages", href: "/status-pages" }]}
      />
      <PageBody>
        <StatusPageEditor {...page.data.view} tab={tab ?? undefined} />
      </PageBody>
    </>
  );
}
