import { NoAccess } from "@/components/no-access";
import { aiSettingsProps } from "@/server/actions/ai";
import { requireOrg } from "@/server/auth";
import { AiProviders } from "./ai-providers";

export const metadata = { title: "AI providers" };

export default async function AiProvidersPage() {
  const ctx = await requireOrg();
  // The keys and the bill are the whole organization's.
  if (!ctx.isAdmin || ctx.projectIds) return <NoAccess permission="integrations.manage" />;
  return <AiProviders {...(await aiSettingsProps())} />;
}
