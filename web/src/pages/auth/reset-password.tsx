import { ResetPasswordForm } from "@/screens/auth/reset-password/reset-password-form";
import { AuthFrame } from "@/frames/auth";
import { useSearchParams } from "@/lib/navigation";
import { useTitle } from "@/lib/page/title";

export default function Page() {
  useTitle("Choose a new password", true);
  const search = useSearchParams();
  return (
    <AuthFrame>
      <ResetPasswordForm token={search.get("token")} invalid={search.get("error") === "INVALID_TOKEN"} />
    </AuthFrame>
  );
}
