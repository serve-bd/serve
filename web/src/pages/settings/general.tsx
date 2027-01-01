import type * as React from "react";
import { DashboardSettings } from "@/screens/settings/dashboard/dashboard-settings";
import { GeneralSettings } from "@/screens/settings/general-settings";
import { usePage } from "@/lib/page/use-page";

type Data = { general: React.ComponentProps<typeof GeneralSettings>; dashboard: React.ComponentProps<typeof DashboardSettings> };

export default function Page() {
  const page = usePage<Data>("/api/app/settings/general", "Settings");
  if (!page.data) return page.state;
  return (
    <>
      <GeneralSettings {...page.data.general} />
      <DashboardSettings {...page.data.dashboard} />
    </>
  );
}
