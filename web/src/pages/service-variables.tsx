import type * as React from "react";
import { VariablesEditor } from "@/app/(app)/projects/[projectId]/services/[serviceId]/variables/variables-editor";
import { PageBody } from "@/components/shell/page-header";
import { useServiceApi } from "../service-frame";
import { useSearchParams } from "@/lib/navigation";
import { usePage } from "../use-page";

type Props = React.ComponentProps<typeof VariablesEditor>;

export default function Page() {
  const tab = useSearchParams().get("tab");
  const page = usePage<Omit<Props, "initialTab">>(useServiceApi("variables"), "Variables");
  if (!page.data) return page.state;
  return (
    <PageBody>
      <VariablesEditor {...page.data} initialTab={tab === "previews" ? "previews" : "main"} />
    </PageBody>
  );
}
