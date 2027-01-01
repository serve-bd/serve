import type * as React from "react";
import { SecretProviders } from "@/app/(app)/integrations/secrets/secret-providers";
import { usePage } from "../use-page";

export default function Page() {
  const page = usePage<{ view: React.ComponentProps<typeof SecretProviders> }>("/api/app/page/secrets", "Secret managers");
  return page.data ? <SecretProviders {...page.data.view} /> : page.state;
}
