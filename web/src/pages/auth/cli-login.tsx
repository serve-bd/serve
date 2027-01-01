import type * as React from "react";
import { CliLoginScreen } from "@/screens/auth/cli-login/cli-screen";
import { AuthFrame } from "@/frames/auth";
import { useSearchParams } from "@/lib/navigation";
import { useTitle } from "@/lib/page/title";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const search = useSearchParams();
  const page = usePage<{ view: React.ComponentProps<typeof CliLoginScreen> }>(`/api/app/page/cli-login?${search}`, "");
  useTitle("Sign in the CLI", true);
  return page.data ? (
    <AuthFrame>
      <CliLoginScreen {...page.data.view} />
    </AuthFrame>
  ) : (
    page.state
  );
}
