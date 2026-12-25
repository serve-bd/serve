import { AgentApp } from "@/components/agent/agent-app";
import { NoAccess } from "@/components/no-access";
import { choicesOf } from "@/server/agent/chats";
import { requireOrg } from "@/server/auth";

export default async function AgentLayout({ children }: LayoutProps<"/agent">) {
  const ctx = await requireOrg();
  if (!ctx.can("agent.use")) return <NoAccess permission="agent.use" />;
  const { choices, first } = await choicesOf(ctx.org.id);
  return (
    <>
      <AgentApp choices={choices} first={first} isAdmin={ctx.isAdmin} />
      {children}
    </>
  );
}
