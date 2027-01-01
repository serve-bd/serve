import * as React from "react";
import useSWR from "swr";
import { LoginForm } from "@/app/(auth)/login/login-form";
import { safeNextPath } from "@/lib/safe-next";
import { useRouter, useSearchParams } from "@/lib/navigation";
import { load } from "../api";
import { AuthFrame } from "../auth-frame";
import { LoadError } from "../states";
import { useTitle } from "../title";

type LoginData = { signedIn: boolean; password: boolean; canReset: boolean; providers: { id: string; label: string }[] };

export default function Login() {
  useTitle("Sign in", true);
  const query = useSearchParams();
  const router = useRouter();
  // Once: signing in here must not count as "already signed in", the form itself moves on then.
  const { data, error } = useSWR<LoginData>("/api/app/login", load, { revalidateOnFocus: false, revalidateIfStale: false });
  const next = safeNextPath(query.get("next"));
  const signedIn = data?.signedIn;
  React.useEffect(() => {
    // Never back to this page, which would loop.
    if (signedIn) router.replace(/^\/login(?:[/?#]|$)/.test(next) ? "/" : next);
  }, [signedIn, next, router]);
  if (error) return <LoadError error={error} />;
  if (!data || signedIn) return null;
  return (
    <AuthFrame>
      <LoginForm next={next} canReset={data.canReset} password={data.password} providers={data.providers} ssoError={query.get("error")} />
    </AuthFrame>
  );
}
