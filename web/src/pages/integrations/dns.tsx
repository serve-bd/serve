import type * as React from "react";
import { DnsAccounts } from "@/screens/integrations/dns/dns-accounts";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<{ view: React.ComponentProps<typeof DnsAccounts> }>("/api/app/page/dns", "DNS providers");
  return page.data ? <DnsAccounts {...page.data.view} /> : page.state;
}
