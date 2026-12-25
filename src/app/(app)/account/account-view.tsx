"use client";

import { showError } from "@/hooks/use-action";
import * as React from "react";
import { useRouter } from "@/hooks/use-router";
import { Laptop, LogOut, ShieldCheck } from "lucide-react";
import QRCode from "qrcode";
import { Dialog, DialogBody, DialogClose, DialogContent, DialogFooter, DialogHeader } from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { Card, CardBody, CardFooter, CardHeader, TimeAgo, Badge } from "@/components/ui/misc";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { toast } from "@/components/ui/toast";
import useSWR from "swr";
import { authClient } from "@/lib/auth-client";
import { useProductName } from "@/components/brand";
import { AppearanceCard } from "./appearance";
import { SignInMethods } from "./sign-in-methods";
import { authErrorMessage, needsFreshSession } from "@/lib/reauth";
import { useConfirmFailure, useFreshSession, useResumeAfterConfirm } from "./confirm-identity";

type SessionRow = { id: string; token: string; userAgent?: string | null; ipAddress?: string | null; createdAt: Date; updatedAt: Date };

function device(ua?: string | null) {
  if (!ua) return "Unknown device";
  const browser = /Edg\//.test(ua) ? "Edge" : /Chrome\//.test(ua) ? "Chrome" : /Firefox\//.test(ua) ? "Firefox" : /Safari\//.test(ua) ? "Safari" : "Browser";
  const os = /Mac OS X/.test(ua) ? "macOS" : /Windows/.test(ua) ? "Windows" : /Android/.test(ua) ? "Android" : /iPhone|iPad/.test(ua) ? "iOS" : /Linux/.test(ua) ? "Linux" : "";
  return `${browser}${os ? ` on ${os}` : ""}`;
}

export function AccountView({
  user,
  providers = [],
  linkError = null,
  reauthError = null,
  hasPassword = true,
  canEmailPasswordLink = false,
  passkeys = null,
}: {
  user: { name: string; email: string; twoFactorEnabled: boolean };
  /** Sign-in providers that are on, which the user may link. */
  providers?: { id: string; label: string }[];
  linkError?: string | null;
  /** Why confirming it is you with a provider failed, from its return to this page. */
  reauthError?: string | null;
  /** False for accounts that only sign in through a provider. */
  hasPassword?: boolean;
  /** Email works and password sign-in is on, so a link to set a password can be sent. */
  canEmailPasswordLink?: boolean;
  /** The passkeys card, placed after two-factor authentication. */
  passkeys?: React.ReactNode;
}) {
  const router = useRouter();
  const [name, setName] = React.useState(user.name);
  const [saving, setSaving] = React.useState(false);
  const [current, setCurrent] = React.useState("");
  const [next, setNext] = React.useState("");
  const [changing, setChanging] = React.useState(false);
  const { data, mutate } = useSWR("account-sessions", async () => {
    const [list, me] = await Promise.all([authClient.listSessions(), authClient.getSession()]);
    // better-auth lists devices only for a recent sign-in: the card asks to confirm it is you.
    return { sessions: (list.data ?? []) as SessionRow[], currentToken: me.data?.session.token ?? null, locked: needsFreshSession(list.error) };
  });
  const sessions = data?.sessions ?? [];
  const currentToken = data?.currentToken ?? null;
  const locked = data?.locked ?? false;
  const load = () => void mutate();
  const { ask, dialog } = useFreshSession();
  useConfirmFailure(reauthError);
  // Back from confirming with a provider: the list loads on its own, so only the saved step is dropped.
  useResumeAfterConfirm("sessions", load);

  return (
    <div className="flex flex-col gap-6">
      <Card>
        <form
          method="post"
          onSubmit={async (e) => {
            e.preventDefault();
            setSaving(true);
            const { error } = await authClient.updateUser({ name });
            setSaving(false);
            if (error) return showError(authErrorMessage(error, "Could not save"));
            router.refresh();
          }}
        >
          <CardHeader title="Profile" />
          <CardBody className="flex flex-col gap-4 py-5">
            <Field label="Name">
              <Input value={name} onChange={(e) => setName(e.target.value)} required />
            </Field>
            <Field label="Email">
              <Input value={user.email} disabled />
            </Field>
          </CardBody>
          <CardFooter className="justify-end">
            <Button type="submit" size="sm" variant="primary" disabled={name === user.name} loading={saving}>
              Save
            </Button>
          </CardFooter>
        </form>
      </Card>

      <AppearanceCard />

      {hasPassword ? (
        <Card>
          <form
            method="post"
            onSubmit={async (e) => {
              e.preventDefault();
              setChanging(true);
              const { error } = await authClient.changePassword({ currentPassword: current, newPassword: next, revokeOtherSessions: true });
              setChanging(false);
              if (error) return showError(authErrorMessage(error, "Could not change password"));
              toast.success("Password changed. Other devices were signed out.");
              setCurrent("");
              setNext("");
              void load();
            }}
          >
            <CardHeader title="Password" />
            <CardBody className="grid grid-cols-1 gap-4 py-5 sm:grid-cols-2">
              <Field label="Current password">
                <Input type="password" value={current} onChange={(e) => setCurrent(e.target.value)} required autoComplete="current-password" />
              </Field>
              <Field label="New password" description="At least 8 characters.">
                <Input type="password" value={next} onChange={(e) => setNext(e.target.value)} required minLength={8} autoComplete="new-password" />
              </Field>
            </CardBody>
            <CardFooter className="justify-end">
              <Button type="submit" size="sm" variant="primary" loading={changing} disabled={!current || next.length < 8}>
                Change password
              </Button>
            </CardFooter>
          </form>
        </Card>
      ) : (
        <SetPasswordCard email={user.email} canEmail={canEmailPasswordLink} />
      )}

      <SignInMethods providers={providers} error={linkError} />

      <TwoFactorCard enabled={user.twoFactorEnabled} hasPassword={hasPassword} />
      {passkeys}

      <Card className="overflow-hidden">
        <CardHeader
          title="Sessions"
          description="Devices signed in to your account."
          actions={
            (sessions.length > 1 || locked) && (
              <Button
                size="sm"
                onClick={async () => {
                  const { error } = await authClient.revokeOtherSessions();
                  if (error) return showError(authErrorMessage(error, "Could not sign out the other devices."));
                  toast.success("Signed out other devices");
                  void load();
                }}
              >
                Sign out others
              </Button>
            )
          }
        />
        {dialog}
        {locked && (
          <div className="flex flex-col gap-3 border-t border-line px-5 py-4 sm:flex-row sm:items-center sm:justify-between">
            <p className="text-sm leading-relaxed text-fg-2">Confirm it's you to see the devices signed in to your account.</p>
            <Button
              size="sm"
              className="self-start sm:self-auto"
              onClick={async () => {
                if (await ask({ key: "sessions" }, "Seeing your signed-in devices needs a recent sign-in.")) void load();
              }}
            >
              <ShieldCheck /> Confirm it's you
            </Button>
          </div>
        )}
        <div className="divide-y divide-line">
          {sessions.map((s) => (
            <div key={s.id} className="flex items-center gap-3 px-5 py-3">
              <Laptop className="size-4 text-muted-foreground" />
              <div className="flex min-w-0 flex-1 flex-col">
                <span className="flex items-center gap-2 text-sm font-medium text-fg">
                  {device(s.userAgent)} {s.token === currentToken && <Badge tone="ok">This device</Badge>}
                </span>
                <span className="text-xs text-muted-foreground">
                  {s.ipAddress ?? "Unknown IP"} · active <TimeAgo date={s.updatedAt} />
                </span>
              </div>
              {s.token !== currentToken && (
                <Button
                  size="icon-sm"
                  variant="ghost"
                  aria-label="Sign out"
                  onClick={async () => {
                    const { error } = await authClient.revokeSession({ token: s.token });
                    if (error) return showError(authErrorMessage(error, "Could not sign out that device."));
                    void load();
                  }}
                >
                  <LogOut />
                </Button>
              )}
            </div>
          ))}
        </div>
      </Card>
    </div>
  );
}

/** For accounts without a password: changing one needs the current one, so offer a link to set it. */
function SetPasswordCard({ email, canEmail }: { email: string; canEmail: boolean }) {
  const [sending, setSending] = React.useState(false);
  return (
    <Card>
      <CardHeader title="Password" description="You sign in through a linked provider. This account has no password yet." />
      <CardBody className="py-5 text-sm leading-relaxed text-fg-2">
        {canEmail
          ? `To set one, we email a link to ${email}. Setting the password signs you out of every device.`
          : "Email is not set up or password sign-in is off, so a link cannot be sent. An instance admin can create a password reset link for you."}
      </CardBody>
      {canEmail && (
        <CardFooter className="justify-end">
          <Button
            size="sm"
            variant="primary"
            loading={sending}
            onClick={async () => {
              setSending(true);
              const { error } = await authClient.requestPasswordReset({ email, redirectTo: "/reset-password" });
              setSending(false);
              if (error) return showError(authErrorMessage(error, "Could not send the link"));
              toast.success(`Link sent to ${email}`);
            }}
          >
            Email me a link
          </Button>
        </CardFooter>
      )}
    </Card>
  );
}

function TwoFactorCard({ enabled, hasPassword }: { enabled: boolean; hasPassword: boolean }) {
  const router = useRouter();
  const [open, setOpen] = React.useState(false);
  const productName = useProductName();
  const [step, setStep] = React.useState<"password" | "scan">("password");
  const [password, setPassword] = React.useState("");
  const [code, setCode] = React.useState("");
  const [qr, setQr] = React.useState<string | null>(null);
  const [backupCodes, setBackupCodes] = React.useState<string[]>([]);
  const [pending, setPending] = React.useState(false);

  const reset = () => {
    setStep("password");
    setPassword("");
    setCode("");
    setQr(null);
    setBackupCodes([]);
  };

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    setPending(true);
    try {
      if (enabled) {
        const { error } = await authClient.twoFactor.disable({ password });
        if (error) return showError(authErrorMessage(error, "Could not disable two-factor authentication"));
        setOpen(false);
        router.refresh();
      } else if (step === "password") {
        // The authenticator app lists the account under the white-label name.
        const { data, error } = await authClient.twoFactor.enable({ password, issuer: productName });
        if (error || !data || !("totpURI" in data)) return showError(authErrorMessage(error, "That password is not right."));
        setQr(await QRCode.toDataURL(data.totpURI, { margin: 1, width: 200 }));
        setBackupCodes(data.backupCodes);
        setStep("scan");
      } else {
        const { error } = await authClient.twoFactor.verifyTotp({ code });
        if (error) return showError(authErrorMessage(error, "That code is not valid."));
        setOpen(false);
        router.refresh();
      }
    } finally {
      setPending(false);
    }
  }

  return (
    <Card>
      <CardHeader
        title="Two-factor authentication"
        description="Require a code from an authenticator app when signing in."
        actions={
          hasPassword && (
            <Button
              size="sm"
              variant={enabled ? "secondary" : "primary"}
              onClick={() => {
                reset();
                setOpen(true);
              }}
            >
              <ShieldCheck /> {enabled ? "Disable" : "Enable"}
            </Button>
          )
        }
      />
      <CardBody>
        <p className="flex items-center gap-2 text-sm text-fg-2">
          <span className={`size-2 rounded-full ${enabled ? "bg-ok" : "bg-idle"}`} />
          {enabled ? "Enabled" : "Not enabled"}
        </p>
        {!hasPassword && <p className="mt-2 text-sm text-muted-foreground">It protects password sign-in and needs your password to turn on or off. Set a password first.</p>}
      </CardBody>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent size="sm">
          <form method="post" onSubmit={submit}>
            <DialogHeader
              title={enabled ? "Disable two-factor authentication" : step === "password" ? "Enable two-factor authentication" : "Scan the QR code"}
              description={step === "scan" ? "Scan with 1Password, Google Authenticator or any TOTP app, then enter the code." : "Confirm your password to continue."}
            />
            <DialogBody>
              {step === "password" ? (
                <Field label="Password">
                  <Input type="password" value={password} onChange={(e) => setPassword(e.target.value)} required autoFocus autoComplete="current-password" />
                </Field>
              ) : (
                <>
                  {qr && <img src={qr} alt="Authenticator QR code" className="mx-auto size-[200px] rounded-xl border border-line bg-white p-2" />}
                  <Field label="6-digit code">
                    <Input
                      value={code}
                      onChange={(e) => setCode(e.target.value.replace(/\D/g, ""))}
                      required
                      autoFocus
                      inputMode="numeric"
                      maxLength={6}
                      className="text-center font-mono text-lg tracking-[0.4em]"
                    />
                  </Field>
                  <div className="rounded-xl border border-line bg-surface-2 p-3">
                    <p className="mb-2 text-xs font-medium text-fg-2">Backup codes — store them somewhere safe</p>
                    <div className="grid grid-cols-2 gap-1 font-mono text-xs text-muted-foreground">
                      {backupCodes.map((c) => (
                        <span key={c}>{c}</span>
                      ))}
                    </div>
                  </div>
                </>
              )}
            </DialogBody>
            <DialogFooter>
              <DialogClose render={<Button variant="ghost" size="sm" />}>Cancel</DialogClose>
              <Button type="submit" size="sm" variant={enabled ? "danger" : "primary"} loading={pending}>
                {enabled ? "Disable" : step === "password" ? "Continue" : "Verify and enable"}
              </Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>
    </Card>
  );
}
