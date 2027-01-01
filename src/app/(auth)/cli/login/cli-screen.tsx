import type * as React from "react";
import Link from "@/components/link";
import { buttonVariants } from "@/components/ui/button";
import { TimeAgo } from "@/components/ui/misc";
import { AuthCard } from "../../_components/auth-card";
import { CliApproval, CodeForm } from "./cli-approval";

export type CliLogin =
  /** No code, or one that cannot be a code. */
  | { step: "code"; wrong: boolean }
  | { step: "limited" }
  /** Unknown, used and expired codes read the same. */
  | { step: "invalid" }
  | { step: "answered" }
  | ({ step: "ask"; client: string; ip: string | null; createdAt: string; email: string } & React.ComponentProps<typeof CliApproval>);

/** The page that lets the serve command line act as the person. */
export function CliLoginScreen({ login }: { login: CliLogin }) {
  switch (login.step) {
    case "code":
      return (
        <AuthCard
          eyebrow="Serve CLI"
          title="Sign in the CLI"
          description={login.wrong ? "That code does not look right. Type the code your terminal shows." : "Type the code your terminal shows after serve login."}
        >
          <CodeForm />
        </AuthCard>
      );
    case "limited":
      return (
        <AuthCard eyebrow="Serve CLI" title="Too many codes tried" description="Wait a minute, then reload this page.">
          <CodeForm />
        </AuthCard>
      );
    case "invalid":
      return (
        <AuthCard
          eyebrow="Serve CLI"
          title="Code not valid"
          description="No sign-in waits for this code. Codes work once and for 10 minutes. Check the code, or run serve login again."
        >
          <CodeForm />
        </AuthCard>
      );
    case "answered":
      return (
        <AuthCard eyebrow="Serve CLI" title="Already answered" description="This sign-in was already approved or denied. You can close this tab.">
          <Link href="/" className={buttonVariants({ variant: "secondary", size: "lg", className: "w-full" })}>
            Go to the dashboard
          </Link>
        </AuthCard>
      );
    default: {
      const { step: _, ip, createdAt, email, ...approval } = login;
      return (
        <AuthCard
          eyebrow="Serve CLI"
          title="Sign in the CLI"
          description={
            <>
              The CLI on <span className="text-fg-2">{login.client}</span> (from <span className="text-fg-2">{ip ?? "an unknown address"}</span>, asked{" "}
              <TimeAgo date={createdAt} className="text-fg-2" />) asks to act as <span className="text-fg-2">{email}</span>. Only approve a code you see in your own terminal right
              now, after running <code className="font-mono text-sm text-fg-2">serve login</code> yourself.
            </>
          }
        >
          <CliApproval {...approval} />
        </AuthCard>
      );
    }
  }
}
