import type * as React from "react";
import { CertificatesView } from "@/app/(app)/certificates/certificates-view";
import { usePage } from "../use-page";

export default function Certificates() {
  const page = usePage<React.ComponentProps<typeof CertificatesView>>("/api/app/certificates", "Certificates");
  return page.data ? <CertificatesView {...page.data} /> : page.state;
}
