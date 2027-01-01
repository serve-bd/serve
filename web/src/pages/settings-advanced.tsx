import type * as React from "react";
import { AdvancedSettings } from "@/app/(app)/settings/advanced/advanced-settings";
import { CleanupPolicy } from "@/app/(app)/settings/advanced/cleanup-policy";
import { usePage } from "../use-page";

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
