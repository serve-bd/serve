import { ResetPasswordForm } from "@/app/(auth)/reset-password/reset-password-form";
import { AuthFrame } from "../auth-frame";
import { useSearchParams } from "@/lib/navigation";
import { useTitle } from "../title";

export default function Page() {
  useTitle("Choose a new password", true);
  const search = useSearchParams();
  return (
    <AuthFrame>
      <ResetPasswordForm token={search.get("token")} invalid={search.get("error") === "INVALID_TOKEN"} />
    </AuthFrame>
  );
}
