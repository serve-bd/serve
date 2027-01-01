import type * as React from "react";
import { BranchesView } from "@/screens/service/branches/branches-view";
import { PageBody } from "@/components/shell/page-header";
import { useServiceApi } from "@/frames/service";
import { usePage } from "@/lib/page/use-page";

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
