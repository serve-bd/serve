import type * as React from "react";
import { StorageDestinations } from "@/screens/integrations/storage/storage";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof StorageDestinations>>("/api/app/storage", "Backup storage");
  return page.data ? <StorageDestinations {...page.data} /> : page.state;
}
