import type * as React from "react";
import { RuntimeLogs } from "@/app/(app)/projects/[projectId]/services/[serviceId]/logs/runtime-logs";
import { PageBody } from "@/components/shell/page-header";
import { useServiceApi } from "../service-frame";
import { useSearchParams } from "@/lib/navigation";
import { usePage } from "../use-page";

type Props = React.ComponentProps<typeof RuntimeLogs>;

export default function Page() {
  const container = useSearchParams().get("container");
  const page = usePage<Omit<Props, "initialContainer">>(useServiceApi("logs"), "Logs");
  if (!page.data) return page.state;
  return (
    <PageBody>
      <RuntimeLogs {...page.data} initialContainer={container} />
    </PageBody>
  );
}
