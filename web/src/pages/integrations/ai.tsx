import type * as React from "react";
import { AiProviders } from "@/screens/integrations/ai/ai-providers";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<{ view: React.ComponentProps<typeof AiProviders> }>("/api/app/page/ai", "AI providers");
  return page.data ? <AiProviders {...page.data.view} /> : page.state;
}
