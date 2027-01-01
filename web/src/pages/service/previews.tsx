import type * as React from "react";
import { PreviewsList } from "@/screens/service/previews/previews-list";
import { PageBody } from "@/components/shell/page-header";
import { useServiceApi } from "@/frames/service";
import { usePage } from "@/lib/page/use-page";

type Props = React.ComponentProps<typeof PreviewsList>;

export default function Page() {
  const page = usePage<Props>(useServiceApi("previews"), "Previews");
  if (!page.data) return page.state;
  return (
    <PageBody>
      <PreviewsList {...page.data} />
    </PageBody>
  );
}
