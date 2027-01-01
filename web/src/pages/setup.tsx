import { SetupForm } from "@/app/(auth)/setup/setup-form";
import { AuthFrame } from "../auth-frame";
import { useTitle } from "../title";
import { usePage } from "../use-page";

/** The first account. Once there is one, the answer leads to the sign-in page. */
export default function Page() {
  const page = usePage<object>("/api/app/public/setup", "");
  useTitle("Set up", true);
  return page.data ? (
    <AuthFrame>
      <SetupForm />
    </AuthFrame>
  ) : (
    page.state
  );
}
