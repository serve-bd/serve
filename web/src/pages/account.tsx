import type * as React from "react";
import { AccountView } from "@/screens/account/account-view";
import { PasskeysCard } from "@/screens/account/passkeys";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { useSearchParams } from "@/lib/navigation";
import { usePage } from "@/lib/page/use-page";

type Data = { view: Omit<React.ComponentProps<typeof AccountView>, "passkeys">; passkeys: React.ComponentProps<typeof PasskeysCard> };

export default function Page() {
  const search = useSearchParams();
  const page = usePage<Data>(`/api/app/page/account?${search}`, "Account");
  if (!page.data) return page.state;
  return (
    <>
      <PageHeader title="Account" />
      <PageBody className="max-w-3xl">
        <AccountView {...page.data.view} passkeys={<PasskeysCard {...page.data.passkeys} />} />
      </PageBody>
    </>
  );
}
