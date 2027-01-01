import type * as React from "react";
import useSWR from "swr";
import { DataBrowser } from "@/app/(app)/projects/[projectId]/services/[serviceId]/data/data-view";
import { PageBody } from "@/components/shell/page-header";
import { explorerOverview } from "@/actions/database-explorer";
import { useServiceApi } from "../service-frame";
import { LoadError, Loading } from "../states";
import { usePage } from "../use-page";

type Props = React.ComponentProps<typeof DataBrowser>;

export default function Page() {
  const page = usePage<Omit<Props, "error" | "initial">>(useServiceApi("data"), "Data");
  // Once: the screen reads again itself.
  const { data: read, error } = useSWR(page.data?.running ? ["database-tables", page.data.serviceId] : null, ([, id]) => explorerOverview(id), {
    revalidateOnFocus: false,
    revalidateIfStale: false,
  });
  if (!page.data) return page.state;
  if (error) return <LoadError error={error} />;
  if (page.data.running && !read) return <Loading />;
  return (
    <PageBody>
      <DataBrowser {...page.data} error={read && !read.ok ? read.error : null} initial={read?.ok ? read.data : null} />
    </PageBody>
  );
}
