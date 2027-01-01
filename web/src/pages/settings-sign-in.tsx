import type * as React from "react";
import { SignInSettingsView } from "@/app/(app)/settings/sign-in/sign-in-settings";
import { usePage } from "../use-page";

export default function Page() {
  const page = usePage<{ view: React.ComponentProps<typeof SignInSettingsView> }>("/api/app/page/sign-in", "Sign-in");
  return page.data ? <SignInSettingsView {...page.data.view} /> : page.state;
}
