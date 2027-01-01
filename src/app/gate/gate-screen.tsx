import { AuthCard } from "../(auth)/_components/auth-card";
import { GuestForm } from "./guest-form";
import { SwitchAccount } from "./switch-account";

export type Gate =
  | { step: "invalid" }
  /** Guests sign in here; `teamHref` leads the team to its own sign-in. */
  | { step: "guest"; name: string; s: string; h: string; p: string; teamHref: string | null }
  | { step: "refused"; name: string; email: string };

/** The login wall in front of an app. */
export function GateScreen({ gate }: { gate: Gate }) {
  if (gate.step === "invalid") return <AuthCard title="Link not valid" description="This app does not ask for a sign-in here. Open the app again." />;
  if (gate.step === "guest")
    return (
      <AuthCard title={`Sign in to ${gate.name}`} description="This app is private. Sign in with the email and password you were given.">
        <GuestForm s={gate.s} h={gate.h} p={gate.p} teamHref={gate.teamHref} />
      </AuthCard>
    );
  return (
    <AuthCard
      title="No access"
      description={
        <>
          You are signed in as <span className="text-fg-2">{gate.email}</span>, who cannot open {gate.name}. Ask an admin to add you to its project.
        </>
      }
    >
      <SwitchAccount />
    </AuthCard>
  );
}
