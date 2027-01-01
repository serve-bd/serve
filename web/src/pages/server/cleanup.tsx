import * as React from "react";
import { CleanupView } from "@/screens/server/cleanup/cleanup-view";
import { load } from "@/lib/page/load";
import { useServerApi } from "@/frames/server";
import { usePage } from "@/lib/page/use-page";

type Props = React.ComponentProps<typeof CleanupView>;

export default function Page() {
  const api = useServerApi();
  const page = usePage<Omit<Props, "usage" | "disk">>(api.page("cleanup"), "Docker cleanup");
  // The page shows at once; these come when Docker has counted, and again after a cleanup ran.
  const [usageUrl, diskUrl, lastAt] = [api.live("usage"), api.live("disk"), page.data?.lastAt];
  // biome-ignore lint/correctness/useExhaustiveDependencies: a new cleanup changes the counts
  const live = React.useMemo(() => ({ usage: load(usageUrl) as Props["usage"], disk: (load(diskUrl) as Props["disk"]).catch(() => null) }), [usageUrl, diskUrl, lastAt]);
  return page.data ? <CleanupView {...page.data} {...live} /> : page.state;
}
