import type * as React from "react";
import { GitProviders } from "@/app/(app)/integrations/git/git-providers";
import { usePage } from "../use-page";

export default function Page() {
  const page = usePage<{ view: React.ComponentProps<typeof GitProviders> }>("/api/app/page/git", "Git providers");
  return page.data ? <GitProviders {...page.data.view} /> : page.state;
}
