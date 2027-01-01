import type * as React from "react";
import { DashboardSettings } from "@/app/(app)/settings/dashboard/dashboard-settings";
import { GeneralSettings } from "@/app/(app)/settings/general-settings";
import { usePage } from "../use-page";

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
