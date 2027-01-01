import type * as React from "react";
import { NotificationChannels } from "@/screens/integrations/notifications/channels";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof NotificationChannels>>("/api/app/notifications", "Notifications");
  return page.data ? <NotificationChannels {...page.data} /> : page.state;
}
