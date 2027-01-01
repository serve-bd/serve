import { type UsageData, UsageView } from "@/screens/organization/usage/usage-view";
import { usePage } from "@/lib/page/use-page";

export default function Usage() {
  const page = usePage<UsageData>("/api/app/usage", "Usage", { keep: true });
  if (!page.data) return page.state;
  return <UsageView {...page.data} />;
}
