import type * as React from "react";
import { ForgotPasswordForm } from "@/app/(auth)/forgot-password/forgot-password-form";
import { AuthFrame } from "../auth-frame";
import { useTitle } from "../title";
import { usePage } from "../use-page";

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
