import type * as React from "react";
import { GitProviders } from "@/screens/integrations/git/git-providers";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<{ view: React.ComponentProps<typeof GitProviders> }>("/api/app/page/git", "Git providers");
  return page.data ? <GitProviders {...page.data.view} /> : page.state;
}
