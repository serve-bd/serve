import type * as React from "react";
import { useParams } from "react-router";
import { CloudflareAccount, CloudflareAccounts } from "@/screens/integrations/cloudflare/accounts";
import { usePage } from "@/lib/page/use-page";

type Data = { account: React.ComponentProps<typeof CloudflareAccount> | null; accounts?: React.ComponentProps<typeof CloudflareAccounts> | null };

/** The accounts, or the page of one: with a single account the first page is that one's. */
export default function Page() {
  const { accountId } = useParams();
  const page = usePage<Data>(accountId ? `/api/app/page/cloudflare-account/${encodeURIComponent(accountId)}` : "/api/app/page/cloudflare", "Cloudflare");
  if (!page.data) return page.state;
  const { account, accounts } = page.data;
  return account ? <CloudflareAccount {...account} /> : accounts ? <CloudflareAccounts {...accounts} /> : null;
}
