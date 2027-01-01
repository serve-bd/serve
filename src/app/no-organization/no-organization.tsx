import { Logo } from "@/components/brand";
import { NoOrgActions } from "./actions";

/** For someone who is in no organization yet. */
export function NoOrganization({ canCreate }: { canCreate: boolean }) {
  return (
    <div className="flex min-h-screen flex-col items-center justify-center gap-6 px-4 text-center">
      <Logo />
      <div className="flex max-w-sm flex-col gap-2">
        <h1 className="text-2xl font-medium">You&apos;re not in an organization</h1>
        <p className="text-sm leading-relaxed text-muted-foreground">
          {canCreate ? "Ask an admin for an invite link, or create your own organization." : "Ask an admin of this server to invite you. Your invite link brings you straight in."}
        </p>
      </div>
      <NoOrgActions canCreate={canCreate} />
    </div>
  );
}
