import type * as React from "react";
import { Registries } from "@/screens/integrations/registries/registries";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof Registries>>("/api/app/registries", "Registries");
  return page.data ? <Registries {...page.data} /> : page.state;
}
