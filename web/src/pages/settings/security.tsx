import type * as React from "react";
import { SecurityView } from "@/screens/settings/security/security-view";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<{ view: React.ComponentProps<typeof SecurityView> }>("/api/app/page/security", "Security");
  return page.data ? <SecurityView {...page.data.view} /> : page.state;
}
