import type * as React from "react";
import { useParams } from "react-router";
import { InviteScreen } from "@/app/(auth)/invite/[id]/invite-screen";
import { AuthFrame } from "../auth-frame";
import { useTitle } from "../title";
import { usePage } from "../use-page";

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
