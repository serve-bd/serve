import type * as React from "react";
import { ImageScanCard } from "@/screens/server/security/image-scan-card";
import { useServerApi } from "@/server-frame";
import { usePage } from "@/use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof ImageScanCard>>(useServerApi().page("scans"), "Image scans");
  return page.data ? <ImageScanCard {...page.data} /> : page.state;
}
