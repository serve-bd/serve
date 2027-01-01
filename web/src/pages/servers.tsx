import type * as React from "react";
import { Plus } from "lucide-react";
import { ServerList } from "@/screens/servers/server-list";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { buttonVariants } from "@/components/ui/button";
import Link from "@/components/link";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof ServerList>>("/api/app/servers", "Servers", { keep: true });
  if (!page.data) return page.state;
  return (
    <>
      <PageHeader
        title="Servers"
        actions={
          page.data.canAdd && (
            <Link href="/servers/new" className={buttonVariants({ variant: "primary", size: "sm" })}>
              <Plus /> Add server
            </Link>
          )
        }
      />
      <PageBody>
        <ServerList {...page.data} />
      </PageBody>
    </>
  );
}
