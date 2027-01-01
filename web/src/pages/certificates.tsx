import type * as React from "react";
import { CertificatesView } from "@/screens/certificates/certificates-view";
import { usePage } from "@/lib/page/use-page";

export default function Certificates() {
  const page = usePage<React.ComponentProps<typeof CertificatesView>>("/api/app/certificates", "Certificates", { keep: true });
  return page.data ? <CertificatesView {...page.data} /> : page.state;
}
