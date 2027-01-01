import type * as React from "react";
import { OAuthApproval } from "@/screens/oauth/oauth-approval";
import { OAuthProblem } from "@/screens/oauth/oauth-problem";
import { Logo } from "@/components/brand";
import { useSearchParams } from "@/lib/navigation";
import { useTitle } from "@/lib/page/title";
import { usePage } from "@/lib/page/use-page";

type Data = { approval: React.ComponentProps<typeof OAuthApproval> | null; problem: React.ComponentProps<typeof OAuthProblem> | null };

/** Connecting an app: one card in the middle, nothing beside it. */
export default function Page() {
  const search = useSearchParams();
  const page = usePage<Data>(`/api/app/page/oauth-authorize?${search}`, "");
  useTitle("Connect an app", true);
  if (!page.data) return page.state;
  const { approval, problem } = page.data;
  return (
    <main className="flex min-h-dvh flex-col items-center justify-center bg-bg px-4 py-10">
      <Logo className="mb-7 gap-2.5" markClassName="size-7" logoClassName="h-8" textClassName="text-base" />
      <div className="w-full max-w-[460px] animate-rise">
        {approval && <OAuthApproval {...approval} />}
        {problem && <OAuthProblem {...problem} />}
      </div>
    </main>
  );
}
