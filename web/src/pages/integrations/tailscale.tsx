import type * as React from "react";
import { LockKeyhole } from "lucide-react";
import { Tailnets } from "@/screens/integrations/tailscale/tailnets";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { Card, EmptyState } from "@/components/ui/misc";
import { usePage } from "@/lib/page/use-page";

/** Servers join the instance's tailnet: `view` is null for everyone but Root admins. */
export default function Page() {
  const page = usePage<{ view: React.ComponentProps<typeof Tailnets> | null }>("/api/app/page/tailscale", "Tailscale");
  if (!page.data) return page.state;
  if (page.data.view) return <Tailnets {...page.data.view} />;
  return (
    <>
      <PageHeader title="Tailscale" />
      <PageBody>
        <Card>
          <EmptyState
            icon={<LockKeyhole />}
            title="Only Root admins manage Tailscale"
            description="Servers join the instance's tailnet, so its connection belongs to the Root organization."
          />
        </Card>
      </PageBody>
    </>
  );
}
