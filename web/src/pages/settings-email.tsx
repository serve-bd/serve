import type * as React from "react";
import { EmailSettingsForm } from "@/app/(app)/settings/email/email-settings";
import { usePage } from "../use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof EmailSettingsForm>>("/api/app/settings/email", "Email");
  return page.data ? <EmailSettingsForm {...page.data} /> : page.state;
}
