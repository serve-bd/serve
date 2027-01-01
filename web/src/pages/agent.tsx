import type * as React from "react";
import { AgentApp } from "@/components/agent/agent-app";
import { usePage } from "@/lib/page/use-page";

/** Every chat: the screen reads the open one from the address, and stays when a new chat gets its own. */
export default function Page() {
  const page = usePage<{ agent: React.ComponentProps<typeof AgentApp> }>("/api/app/page/agent", "Agent");
  return page.data ? <AgentApp {...page.data.agent} /> : page.state;
}
