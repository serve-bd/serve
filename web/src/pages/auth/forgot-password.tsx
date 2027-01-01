import type * as React from "react";
import { ForgotPasswordForm } from "@/screens/auth/forgot-password/forgot-password-form";
import { AuthFrame } from "@/frames/auth";
import { useTitle } from "@/lib/page/title";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<{ view: React.ComponentProps<typeof ForgotPasswordForm> }>("/api/app/public/forgot-password", "");
  useTitle("Reset password", true);
  return page.data ? (
    <AuthFrame>
      <ForgotPasswordForm {...page.data.view} />
    </AuthFrame>
  ) : (
    page.state
  );
}
