"use client";

import { MessageSquare } from "lucide-react";
import { useCan } from "@/components/permissions";
import { Button } from "@/components/ui/button";
import { useRouter } from "@/hooks/use-router";
import { askAgent } from "./handoff";

/** Opens a new chat with this question about the page it is on. */
export function AskAgent({ question, className }: { question: string; className?: string }) {
  const router = useRouter();
  if (!useCan()("agent.use")) return null;
  return (
    <Button
      size="sm"
      className={className}
      onClick={() => {
        askAgent(question);
        router.push("/agent");
      }}
    >
      <MessageSquare /> Ask agent
    </Button>
  );
}
