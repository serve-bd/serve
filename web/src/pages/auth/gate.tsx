import type * as React from "react";
import { GateScreen } from "@/screens/gate/gate-screen";
import { Logo, useProductName } from "@/components/brand";
import { useSearchParams } from "@/lib/navigation";
import { useTitle } from "@/lib/page/title";
import { usePage } from "@/lib/page/use-page";

/** The login wall's page: the brand over a card with the form (visitors here came for an app, not for Serve). */
export default function Page() {
  const name = useProductName();
  const search = useSearchParams();
  const page = usePage<{ view: React.ComponentProps<typeof GateScreen> }>(`/api/app/public/gate?${search}`, "");
  useTitle("Sign in", true);
  if (!page.data) return page.state;
  return (
    <main className="flex min-h-dvh flex-col items-center justify-center bg-bg px-4 py-10">
      <div className="flex w-full max-w-[400px] animate-rise flex-col gap-6">
        <Logo className="gap-2.5 self-center" logoClassName="h-9" textClassName="text-base" />
        <div className="rounded-xl border border-line bg-surface p-7 [&_h1]:text-[21px] [&_header]:mb-6 shadow-[0_1px_0_rgb(255_255_255/0.03)_inset,0_24px_48px_-24px_rgb(0_0_0/0.5)] sm:p-8">
          <GateScreen {...page.data.view} />
        </div>
        <p className="text-center text-xs text-faint">Protected by {name}</p>
      </div>
    </main>
  );
}
