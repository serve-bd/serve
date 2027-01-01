import type * as React from "react";
import { CliLoginScreen } from "@/app/(auth)/cli/login/cli-screen";
import { AuthFrame } from "../auth-frame";
import { useSearchParams } from "@/lib/navigation";
import { useTitle } from "../title";
import { usePage } from "../use-page";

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
