import type * as React from "react";
import { LogDrains } from "@/screens/integrations/log-drains/log-drains";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<{ view: React.ComponentProps<typeof LogDrains> }>("/api/app/page/log-drains", "Log drains");
  return page.data ? <LogDrains {...page.data.view} /> : page.state;
}
