import type * as React from "react";
import { AiTools } from "@/screens/ai-tools/ai-tools";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof AiTools>>("/api/app/ai-tools", "AI tools");
  return page.data ? <AiTools {...page.data} /> : page.state;
}
