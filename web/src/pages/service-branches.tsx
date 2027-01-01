import type * as React from "react";
import { BranchesView } from "@/app/(app)/projects/[projectId]/services/[serviceId]/branches/branches-view";
import { PageBody } from "@/components/shell/page-header";
import { useServiceApi } from "../service-frame";
import { usePage } from "../use-page";

type Props = React.ComponentProps<typeof BranchesView>;

export default function Page() {
  const page = usePage<Omit<Props, "initialView">>(useServiceApi("branches"), "Branches");
  if (!page.data) return page.state;
  return (
    <PageBody>
      <BranchesView {...page.data} initialView={/(^|; )serve-branches-view=canvas/.test(document.cookie) ? "canvas" : "list"} />
    </PageBody>
  );
}
