import type * as React from "react";
import useSWR from "swr";
import { OnboardingWizard } from "@/screens/onboarding/wizard";
import { Logo } from "@/components/brand";
import { load } from "@/lib/page/load";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<{ view: React.ComponentProps<typeof OnboardingWizard> }>("/api/app/page/onboarding", "Welcome");
  const { data: me } = useSWR<{ email: string }>("/api/app/me", load, { revalidateOnFocus: false });
  if (!page.data) return page.state;
  return (
    <div className="min-h-screen">
      <header className="flex h-16 items-center justify-between px-6">
        <Logo />
        <span className="hidden text-sm text-muted-foreground sm:inline">{me && `Signed in as ${me.email}`}</span>
      </header>
      <main className="mx-auto w-full max-w-4xl px-4 pt-6 pb-20">
        <OnboardingWizard {...page.data.view} />
      </main>
    </div>
  );
}
