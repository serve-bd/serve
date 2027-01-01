import type * as React from "react";
import { AiProviders } from "@/app/(app)/integrations/ai/ai-providers";
import { usePage } from "../use-page";

export default function Page() {
  const page = usePage<{ view: React.ComponentProps<typeof AiProviders> }>("/api/app/page/ai", "AI providers");
  return page.data ? <AiProviders {...page.data.view} /> : page.state;
}
