import type * as React from "react";
import { AdvancedSettings } from "@/screens/settings/advanced/advanced-settings";
import { CleanupPolicy } from "@/screens/settings/advanced/cleanup-policy";
import { usePage } from "@/lib/page/use-page";

type Data = { advanced: React.ComponentProps<typeof AdvancedSettings>; cleanup: React.ComponentProps<typeof CleanupPolicy> };

export default function Page() {
  const page = usePage<Data>("/api/app/settings/advanced", "Advanced");
  if (!page.data) return page.state;
  return (
    <>
      <AdvancedSettings {...page.data.advanced} />
      <CleanupPolicy {...page.data.cleanup} />
    </>
  );
}
