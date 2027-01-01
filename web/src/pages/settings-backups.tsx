import type * as React from "react";
import { InstanceBackups } from "@/app/(app)/settings/backups/instance-backups";
import { usePage } from "../use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof InstanceBackups>>("/api/app/settings/backups", "Backups");
  return page.data ? <InstanceBackups {...page.data} /> : page.state;
}
