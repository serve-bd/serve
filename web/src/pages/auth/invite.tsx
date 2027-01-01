import type * as React from "react";
import { useParams } from "react-router";
import { InviteScreen } from "@/screens/auth/invite/invite-screen";
import { AuthFrame } from "@/frames/auth";
import { useTitle } from "@/lib/page/title";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const { id = "" } = useParams();
  const page = usePage<{ view: React.ComponentProps<typeof InviteScreen> }>(`/api/app/public/invite/${encodeURIComponent(id)}`, "");
  useTitle("Invitation", true);
  return page.data ? (
    <AuthFrame>
      <InviteScreen {...page.data.view} />
    </AuthFrame>
  ) : (
    page.state
  );
}
