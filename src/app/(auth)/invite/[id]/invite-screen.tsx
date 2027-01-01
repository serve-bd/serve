import Link from "@/components/link";
import { buttonVariants } from "@/components/ui/button";
import { AuthCard } from "../../_components/auth-card";
import { InviteActions } from "./invite-actions";

export type Invite = { id: string; email: string; organization: string; inviter: string; role: string };

/** An invitation to an organization; null when its link was used, revoked or has expired. */
export function InviteScreen({ invite, signedInAs, hasAccount }: { invite: Invite | null; signedInAs: string | null; hasAccount: boolean }) {
  if (!invite)
    return (
      <AuthCard title="Invite not valid" description="This link was already used, revoked or has expired. Ask an organization admin for a new one.">
        <Link href="/login" className={buttonVariants({ variant: "secondary", size: "lg", className: "w-full" })}>
          Go to sign in
        </Link>
      </AuthCard>
    );
  return (
    <AuthCard
      eyebrow="Invitation"
      title={`Join ${invite.organization}`}
      description={
        <>
          {invite.inviter} invited <span className="text-fg-2">{invite.email}</span> as <span className="text-fg-2">{invite.role}</span>.
        </>
      }
    >
      <InviteActions invitationId={invite.id} email={invite.email} signedInAs={signedInAs} hasAccount={hasAccount} />
    </AuthCard>
  );
}
