import type * as React from "react";
import { useParams } from "react-router";
import { ChannelEditor } from "@/screens/integrations/notifications/editor";
import { usePage } from "@/lib/page/use-page";

/** Changes a notification channel, or makes one for a provider. */
export default function Page() {
  const { channelId, provider = "" } = useParams();
  const url = channelId ? `channel/${encodeURIComponent(channelId)}` : `new-channel/${encodeURIComponent(provider)}`;
  const page = usePage<{ view: React.ComponentProps<typeof ChannelEditor> }>(`/api/app/page/${url}`, channelId ? "Channel" : "New channel");
  return page.data ? <ChannelEditor key={url} {...page.data.view} /> : page.state;
}
